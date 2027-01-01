//! Turns what a barcode scanner sends into a box label or a shipment label.

use logisticos_types::awb::{Awb, ChildAwb};

#[derive(Debug, Clone, PartialEq)]
pub enum Label {
    /// The label on one box.
    Piece(ChildAwb),
    /// The shipment's own label, which does not say which box it is.
    Shipment(Awb),
}

impl Label {
    pub fn master(&self) -> Awb {
        match self {
            Self::Piece(piece) => piece.master(),
            Self::Shipment(awb) => awb.clone(),
        }
    }
}

/// Reads a scan, with or without dashes and in either case. `None` when it is
/// not one of our labels.
pub fn read(raw: &str) -> Option<Label> {
    let s = raw.trim().to_ascii_uppercase();
    // The slicing below is by byte.
    if !s.is_ascii() {
        return None;
    }
    // Rebuilt from its two parts, so one box is always stored under one name.
    let (master, number) = match s.len() {
        17 if !s.contains('-') => s.split_at(14),
        20 if s.as_bytes()[16] == b'-' => (&s[..16], &s[17..]),
        _ => return Awb::parse(&s).ok().map(Label::Shipment),
    };
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ChildAwb::new(&Awb::parse(master).ok()?, number.parse().ok()?).ok().map(Label::Piece)
}

#[cfg(test)]
mod tests {
    use super::*;
    use logisticos_types::awb::{ServiceCode, TenantCode};

    fn m() -> Awb {
        Awb::generate(&TenantCode::new("PH1").unwrap(), ServiceCode::Balikbayan, 9012)
    }

    #[test]
    fn every_form_of_a_box_label_is_the_same_box() {
        let piece = ChildAwb::new(&m(), 2).unwrap();
        for raw in [
            piece.as_str().to_owned(),
            piece.barcode_str(),
            piece.barcode_str().to_lowercase(),
            format!(" {piece}\n"),
        ] {
            assert_eq!(read(&raw), Some(Label::Piece(piece.clone())), "{raw:?}");
        }
    }

    #[test]
    fn a_shipment_label_is_not_a_box() {
        assert_eq!(read(m().as_str()), Some(Label::Shipment(m())));
        assert_eq!(read(&m().barcode_str()), Some(Label::Shipment(m())));
    }

    #[test]
    fn anything_else_is_refused() {
        for raw in ["", "hello", "CM-PH1-B0009012", "CMPH1B0009012Z000", "ÀÀÀÀÀÀÀÀÀÀÀÀÀÀÀÀÀ"] {
            assert_eq!(read(raw), None, "{raw:?}");
        }
    }

    /// `u16` parsing accepts a sign and extra zeros, so these would otherwise be
    /// second names for box 2.
    #[test]
    fn a_box_has_no_second_name() {
        let (dashed, compact) = (m().as_str().to_owned(), m().barcode_str());
        for raw in [format!("{dashed}-+02"), format!("{compact}-00002"), format!("{compact}+02")] {
            assert_eq!(read(&raw), None, "{raw:?}");
        }
    }
}
