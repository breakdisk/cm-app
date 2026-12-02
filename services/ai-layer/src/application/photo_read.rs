//! Read a photo taken in the Move app's prompt box: a parcel, its label, a
//! handwritten note, an envelope, a balikbayan box, or goods to move.
//!
//! The same shape as `classify`: stateless, no session, no tools that act —
//! the model is asked for one structured answer, which is then held to rules
//! it cannot bend. The kinds are a closed set, the numbers are clamped, and
//! every name, phone and address is only ever what the photo shows. The app
//! fills a form with the answer for the customer to check; it never books
//! from it, and when this fails it opens the same form empty.

use logisticos_agent_runtime::claude::{ClaudeApi, ContentBlock};
use logisticos_agent_runtime::session::{AgentMessage, MessageRole};
use logisticos_agent_runtime::tools::ToolDefinition;
use serde::Serialize;
use serde_json::{json, Value};

const TOOL: &str = "read_shipment_photo";
const MAX_ITEMS: usize = 30;
const MAX_FIELD_CHARS: usize = 200;
const MAX_PHONE_CHARS: usize = 24;
const MAX_NOTE_CHARS: usize = 500;

/// Anthropic's per-image ceiling is 5 MB of image data.
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const MEDIA_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/webp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoKind {
    Parcel,
    Document,
    Balikbayan,
    /// Furniture, appliances, pallets: a load for a hired vehicle.
    Load,
    /// Nothing shippable could be made out.
    Unclear,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Party {
    pub name: String,
    pub phone: String,
    /// Street line: building, street, area.
    pub address: String,
    pub city: String,
    /// ISO 3166-1 alpha-2 when the photo makes it plain, else empty.
    pub country: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhotoItem {
    pub name: String,
    pub qty: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhotoReading {
    pub kind: PhotoKind,
    /// 0–1. The app says "check these" below its own threshold.
    pub confidence: f64,
    /// Pieces in the photo, at least 1.
    pub pieces: u32,
    pub items: Vec<PhotoItem>,
    pub description: String,
    /// Only when a weight is printed or written; never estimated.
    pub weight_kg: Option<f64>,
    pub sender: Party,
    pub receiver: Party,
}

const SYSTEM: &str = "You read one photo taken in a delivery app. It may show a parcel, a shipping \
label or airway bill, a handwritten note with addresses, a document or envelope, a balikbayan box, \
or goods to move (furniture, appliances, pallets). Call read_shipment_photo exactly once. \
kind: balikbayan for a balikbayan box; document for papers, envelopes, letters; parcel for boxes, \
packages and pouches a courier carries; load for furniture, appliances, pallets or anything needing \
a vehicle; unclear when nothing shippable can be made out. pieces is how many separate pieces are \
visible or stated on the label ('1 of 3' means 3). \
Sender is the FROM / shipper / return address; receiver is the TO / consignee / deliver-to. When \
only one address is shown with no marking, it is the receiver. \
Copy only what is legible in the photo or written in the customer's note: never invent or complete \
a name, phone number, street or city. Leave a field empty when it is not there. weight_kg only when \
a weight is printed or written on it; never estimate one. country is a two-letter ISO code only \
when the address makes it plain.";

fn party_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "phone": { "type": "string" },
            "address": { "type": "string" },
            "city": { "type": "string" },
            "country": { "type": "string" }
        }
    })
}

pub fn tool() -> ToolDefinition {
    ToolDefinition {
        name: TOOL.into(),
        description: "Report what the photo shows about the shipment.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["parcel", "document", "balikbayan", "load", "unclear"] },
                "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
                "pieces": { "type": "integer", "minimum": 1 },
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": { "name": { "type": "string" }, "qty": { "type": "integer", "minimum": 1 } },
                        "required": ["name", "qty"]
                    }
                },
                "description": { "type": "string" },
                "weight_kg": { "type": "number", "exclusiveMinimum": 0 },
                "sender": party_schema(),
                "receiver": party_schema()
            },
            "required": ["kind", "confidence", "pieces"]
        }),
    }
}

fn clip(s: &str, max: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

fn text_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).map(|s| clip(s, MAX_FIELD_CHARS)).unwrap_or_default()
}

/// Digits, spaces, dashes, brackets and a leading plus — nothing else is a
/// phone number, and a reading that is mostly letters is dropped whole.
fn phone_field(v: &Value) -> String {
    let raw = v.get("phone").and_then(Value::as_str).unwrap_or_default().trim();
    let ok = raw.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')'));
    let digits = raw.chars().filter(char::is_ascii_digit).count();
    if ok && (6..=15).contains(&digits) { clip(raw, MAX_PHONE_CHARS) } else { String::new() }
}

fn country_field(v: &Value) -> String {
    let c = v.get("country").and_then(Value::as_str).unwrap_or_default().trim();
    if c.len() == 2 && c.chars().all(|ch| ch.is_ascii_alphabetic()) { c.to_ascii_uppercase() } else { String::new() }
}

fn party(input: &Value, key: &str) -> Party {
    let Some(v) = input.get(key) else { return Party::default() };
    Party {
        name: text_field(v, "name"),
        phone: phone_field(v),
        address: text_field(v, "address"),
        city: text_field(v, "city"),
        country: country_field(v),
    }
}

/// The model's answer, held to the rules. Anything unreadable is `unclear`
/// with nothing filled in — the app opens the form empty, as it does offline.
pub fn normalise(input: &Value) -> PhotoReading {
    let kind = match input.get("kind").and_then(Value::as_str) {
        Some("parcel") => PhotoKind::Parcel,
        Some("document") => PhotoKind::Document,
        Some("balikbayan") => PhotoKind::Balikbayan,
        Some("load") => PhotoKind::Load,
        _ => PhotoKind::Unclear,
    };
    let confidence = input
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite())
        .map_or(0.0, |c| c.clamp(0.0, 1.0));
    let pieces = input.get("pieces").and_then(Value::as_u64).unwrap_or(1).clamp(1, 99);
    let items = input
        .get("items")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|i| {
                    let name = text_field(i, "name");
                    let qty = i.get("qty").and_then(Value::as_u64).unwrap_or(1).clamp(1, 99);
                    (!name.is_empty()).then(|| PhotoItem { name, qty: u32::try_from(qty).unwrap_or(1) })
                })
                .take(MAX_ITEMS)
                .collect()
        })
        .unwrap_or_default();
    // A printed weight above a tonne is a misread, not a parcel.
    let weight_kg = input
        .get("weight_kg")
        .and_then(Value::as_f64)
        .filter(|w| w.is_finite() && *w > 0.0 && *w <= 1000.0)
        .map(|w| (w * 100.0).round() / 100.0);

    PhotoReading {
        kind,
        confidence,
        pieces: u32::try_from(pieces).unwrap_or(1),
        items,
        description: text_field(input, "description"),
        weight_kg,
        sender: party(input, "sender"),
        receiver: party(input, "receiver"),
    }
}

/// `note` is whatever the customer had typed alongside the photo.
pub async fn read_photo(
    api: &dyn ClaudeApi,
    image_base64: &str,
    media_type: &str,
    note: &str,
) -> anyhow::Result<PhotoReading> {
    let note = clip(note, MAX_NOTE_CHARS);
    let mut content = vec![json!({
        "type": "image",
        "source": { "type": "base64", "media_type": media_type, "data": image_base64 }
    })];
    content.push(json!({
        "type": "text",
        "text": if note.is_empty() {
            "Read this photo.".to_owned()
        } else {
            format!("Read this photo. The customer also wrote: {note}")
        }
    }));
    let messages = [AgentMessage { role: MessageRole::User, content: Value::Array(content) }];
    let response = api.send(SYSTEM, &messages, &[tool()]).await?;
    let answer = response.content.iter().find_map(|b| match b {
        ContentBlock::ToolUse { name, input, .. } if name == TOOL => Some(input),
        _ => None,
    });
    match answer {
        Some(input) => Ok(normalise(input)),
        None => anyhow::bail!("the model answered without reading the photo"),
    }
}

/// Cheap checks before an image costs a model call: a known type, real
/// base64, and under the size the model accepts.
pub fn check_image(image_base64: &str, media_type: &str) -> Result<(), String> {
    if !MEDIA_TYPES.contains(&media_type) {
        return Err("media_type is image/jpeg, image/png or image/webp".into());
    }
    let len = image_base64.len();
    if len == 0 {
        return Err("image_base64 is empty".into());
    }
    if len / 4 * 3 > MAX_IMAGE_BYTES {
        return Err("the photo is over 5 MB".into());
    }
    if !len.is_multiple_of(4)
        || !image_base64.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("image_base64 is not base64".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_reads_into_both_parties() {
        let r = normalise(&json!({
            "kind": "parcel", "confidence": 0.9, "pieces": 2,
            "sender": { "name": "  Ana   Cruz ", "phone": "+971 50 123 4567", "city": "Abu Dhabi", "country": "ae" },
            "receiver": { "name": "Ben Reyes", "address": "12 Marina St", "city": "Dubai", "country": "AE" }
        }));
        assert_eq!(r.kind, PhotoKind::Parcel);
        assert_eq!(r.pieces, 2);
        assert_eq!(r.sender.name, "Ana Cruz");
        assert_eq!(r.sender.phone, "+971 50 123 4567");
        assert_eq!(r.sender.country, "AE");
        assert_eq!(r.receiver.address, "12 Marina St");
    }

    #[test]
    fn an_unreadable_answer_is_unclear_with_nothing_filled() {
        let r = normalise(&json!({ "kind": "spaceship", "confidence": 7, "pieces": 0 }));
        assert_eq!(r.kind, PhotoKind::Unclear);
        assert_eq!(r.confidence, 1.0);
        assert_eq!(r.pieces, 1);
        assert_eq!(r.sender, Party::default());
        assert_eq!(r.receiver, Party::default());
    }

    #[test]
    fn a_phone_that_is_not_a_phone_is_dropped() {
        let r = normalise(&json!({ "kind": "parcel", "confidence": 1, "pieces": 1,
            "receiver": { "phone": "call me maybe" }, "sender": { "phone": "12" } }));
        assert_eq!(r.receiver.phone, "");
        assert_eq!(r.sender.phone, "");
    }

    #[test]
    fn a_country_must_be_a_two_letter_code() {
        let r = normalise(&json!({ "kind": "parcel", "confidence": 1, "pieces": 1,
            "receiver": { "country": "Philippines" } }));
        assert_eq!(r.receiver.country, "");
    }

    #[test]
    fn a_weight_is_kept_only_when_plausible() {
        let ok = normalise(&json!({ "kind": "parcel", "confidence": 1, "pieces": 1, "weight_kg": 1.234 }));
        assert_eq!(ok.weight_kg, Some(1.23));
        let bad = normalise(&json!({ "kind": "parcel", "confidence": 1, "pieces": 1, "weight_kg": 50_000 }));
        assert_eq!(bad.weight_kg, None);
    }

    #[test]
    fn the_image_is_checked_before_a_model_call() {
        assert!(check_image("aGVsbG8=", "image/jpeg").is_ok());
        assert!(check_image("aGVsbG8=", "image/gif").is_err());
        assert!(check_image("", "image/jpeg").is_err());
        assert!(check_image("not base64!", "image/png").is_err());
    }
}
