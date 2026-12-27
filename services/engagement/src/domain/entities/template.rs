use std::{borrow::Cow, collections::HashMap};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationTemplate {
    pub id: uuid::Uuid,
    pub tenant_id: Option<uuid::Uuid>,
    pub template_id: String,
    pub channel: NotificationChannel,
    pub language: String,
    pub subject: Option<String>,
    pub body: String,
    pub variables: Vec<String>,
    pub is_active: bool,
    pub purpose: TemplatePurpose,
}

/// Whether a template is about the customer's own order, or an offer that needs
/// their yes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplatePurpose {
    Order,
    Marketing,
}

impl TemplatePurpose {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Order => "order",
            Self::Marketing => "marketing",
        }
    }
}

impl NotificationTemplate {
    /// The body with every declared variable filled in.
    ///
    /// The template is markup its author wrote; a variable is data. Email
    /// bodies are sent as HTML, so every value is escaped there, URLs included:
    /// `&amp;` inside an `href` is still the same link. No variable carries
    /// HTML. The other channels are plain text and get values as they are.
    pub fn render(&self, vars: &serde_json::Value) -> Result<String, String> {
        let mut values = HashMap::with_capacity(self.variables.len());
        for var in &self.variables {
            let value = vars.get(var)
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("Missing required variable: {}", var))?;
            let value = if self.channel == NotificationChannel::Email {
                Cow::Owned(escape_html(value))
            } else {
                Cow::Borrowed(value)
            };
            values.insert(var.as_str(), value);
        }
        Ok(substitute(&self.body, |name| values.get(name).map(AsRef::as_ref)))
    }

    /// The subject, filled from any string variable. A subject is a plain-text
    /// header on every channel: nothing is escaped, and line breaks are dropped.
    pub fn render_subject(&self, vars: &serde_json::Value) -> Option<String> {
        self.subject.as_deref().map(|subject| {
            substitute(subject, |name| vars.get(name).and_then(|v| v.as_str()))
                .replace(['\r', '\n'], "")
        })
    }
}

/// Fills `{{name}}` placeholders in one pass over the template, so text that
/// arrives in a value is never treated as another placeholder. A name `lookup`
/// does not know is left as written.
fn substitute<'a>(template: &str, lookup: impl Fn(&str) -> Option<&'a str>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let found = after
            .find("}}")
            .and_then(|end| lookup(&after[..end]).map(|value| (value, end)));
        if let Some((value, end)) = found {
            out.push_str(value);
            rest = &after[end + 2..];
        } else {
            // Step over one brace only: in `{{{name}}` the placeholder starts
            // at the second.
            out.push('{');
            rest = &rest[start + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// Safe in element text and in quoted attribute values. The entities are the
/// ones the campaign inbox decodes back (`api::http::inbox`).
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum NotificationChannel {
    WhatsApp,
    Sms,
    Email,
    Push,
    // Social / CRM integration channels
    Messenger,
    Telegram,
    X,
    Viber,
    WeChat,
    Line,
    Slack,
}

impl NotificationChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WhatsApp => "whatsapp",
            Self::Sms      => "sms",
            Self::Email    => "email",
            Self::Push     => "push",
            Self::Messenger => "messenger",
            Self::Telegram  => "telegram",
            Self::X         => "x",
            Self::Viber     => "viber",
            Self::WeChat    => "wechat",
            Self::Line      => "line",
            Self::Slack     => "slack",
        }
    }
}
