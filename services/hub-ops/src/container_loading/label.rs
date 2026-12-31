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
    // A box label without its dashes: 14 for the shipment, 3 for the box.
    if s.len() == 17 && !s.contains('-') {
        let (master, number) = s.split_at(14);
        let master = Awb::parse(master).ok()?;
        return ChildAwb::new(&master, number.parse().ok()?).ok().map(Label::Piece);
    }
    ChildAwb::parse(&s)
        .map(Label::Piece)
        .or_else(|_| Awb::parse(&s).map(Label::Shipment))
        .ok()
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
}
