//! Keeps phone numbers and email addresses out of the logs.
//!
//! One-time codes and PINs are not masked, they are never logged at all: a
//! masked six-digit code is still half a code.

/// A phone number or email address, short enough to tell two apart and no more:
/// `***4567`, `a***@example.com`.
pub fn mask_contact(contact: &str) -> String {
    if let Some((name, domain)) = contact.rsplit_once('@') {
        return mask_email(name, domain);
    }
    let digits: String = contact.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < PHONE_MIN_DIGITS {
        return "***".into();
    }
    format!("***{}", &digits[digits.len() - 4..])
}

/// Text written by someone else, such as a provider's answer or a database
/// error, with the phone numbers and email addresses in it masked.
///
/// A number written without a `+` counts as a phone from nine digits, so that
/// amounts, ports and error codes stay readable.
pub fn mask_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let phone = international_len(rest);
        let word = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
        let taken = if phone > 0 {
            out.push_str(&mask_contact(&rest[..phone]));
            phone
        } else if word > 0 {
            out.push_str(&mask_word(&rest[..word]));
            word
        } else {
            out.push(first);
            first.len_utf8()
        };
        rest = &rest[taken..];
    }
    out
}

/// The shortest number a text can reach.
const PHONE_MIN_DIGITS: usize = 7;
const BARE_PHONE_MIN_DIGITS: usize = 9;

fn mask_email(name: &str, domain: &str) -> String {
    let mut letters = name.chars();
    match (letters.next(), letters.nth(1)) {
        (Some(first), Some(_)) => format!("{first}***@{domain}"),
        _ => format!("***@{domain}"),
    }
}

/// How much of the start of `text` is a number like `+63 (917) 123-4567`;
/// zero when it is not one.
fn international_len(text: &str) -> usize {
    let Some(number) = text.strip_prefix('+') else { return 0 };
    let (mut digits, mut len) = (0, 0);
    for (at, c) in number.char_indices() {
        match c {
            '0'..='9' => (digits, len) = (digits + 1, at + 2),
            ' ' | '-' | '.' | '(' | ')' => {}
            _ => break,
        }
    }
    if digits < PHONE_MIN_DIGITS { 0 } else { len }
}

/// What an email address is made of, and `%` for one inside a URL.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '@' | '.' | '_' | '%' | '+' | '-')
}

fn mask_word(word: &str) -> String {
    if uuid::Uuid::parse_str(word).is_ok() {
        return word.to_owned();
    }
    if let Some((name, domain)) = word.rsplit_once('@').or_else(|| word.rsplit_once("%40")) {
        return mask_email(name, domain);
    }
    let mut out = String::with_capacity(word.len());
    let mut rest = word;
    while let Some(first) = rest.chars().next() {
        let run = rest.find(|c: char| c.is_ascii_digit() != first.is_ascii_digit()).unwrap_or(rest.len());
        let (part, after) = rest.split_at(run);
        if first.is_ascii_digit() && run >= BARE_PHONE_MIN_DIGITS {
            out.push_str(&mask_contact(part));
        } else {
            out.push_str(part);
        }
        rest = after;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_keeps_its_last_four_digits() {
        assert_eq!(mask_contact("+639171234567"), "***4567");
        assert_eq!(mask_contact("whatsapp:+63 917 123 4567"), "***4567");
    }

    #[test]
    fn too_few_digits_for_a_phone_show_nothing() {
        // Six digits could be a code in the wrong field.
        assert_eq!(mask_contact("482913"), "***");
        assert_eq!(mask_contact("12"), "***");
        assert_eq!(mask_contact(""), "***");
    }

    #[test]
    fn an_email_keeps_one_letter_and_its_domain() {
        assert_eq!(mask_contact("ana.reyes@example.com"), "a***@example.com");
        assert_eq!(mask_contact("ñora@example.com"), "ñ***@example.com");
    }

    #[test]
    fn a_very_short_email_name_is_hidden_whole() {
        assert_eq!(mask_contact("al@example.com"), "***@example.com");
        assert_eq!(mask_contact("@example.com"), "***@example.com");
    }

    #[test]
    fn a_providers_answer_loses_the_number_and_keeps_the_rest() {
        assert_eq!(
            mask_text(r#"{"code":21211,"message":"The 'To' number +639171234567 is not valid.","status":400}"#),
            r#"{"code":21211,"message":"The 'To' number ***4567 is not valid.","status":400}"#,
        );
    }

    #[test]
    fn a_number_is_found_without_a_plus_or_with_spaces() {
        assert_eq!(mask_text("to=639171234567;"), "to=***4567;");
        assert_eq!(mask_text("call +63 (917) 123-4567, please"), "call ***4567, please");
    }

    #[test]
    fn a_database_error_loses_the_address() {
        assert_eq!(
            mask_text("Key (email)=(ana@example.com) already exists."),
            "Key (email)=(a***@example.com) already exists.",
        );
    }

    #[test]
    fn an_address_inside_a_url_is_found() {
        assert_eq!(
            mask_text("error for url (http://identity/push?phone=%2B639171234567&email=ana%40example.com)"),
            "error for url (http://identity/push?phone=%2B***4567&email=a***@example.com)",
        );
    }

    #[test]
    fn what_an_operator_needs_is_left_alone() {
        for text in [
            "shipment 550e8400-e29b-41d4-a716-446655440000 not found",
            "HTTP 503 at 2026-12-31 07:39:00, retry 3 of 5",
            "connection to 10.0.0.12:5432 refused",
            "",
        ] {
            assert_eq!(mask_text(text), text);
        }
    }
}
