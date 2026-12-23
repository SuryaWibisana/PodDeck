//! Decoder for the "proximity pairing" Bluetooth LE advertisement that AirPods broadcast.
//! Input is the Apple (0x004C) manufacturer payload:
//!   [0]=0x07 type  [1]=length  [2]=0x01 (already paired)  [3..5]=model  [5]=status bits
//!   [6]=bud batteries (two nibbles)  [7]=charge flags | case battery  [8]=lid  [9]=colour ...
//! Batteries are sent as 0..=10, so readings move in 10% steps. 15 means "unknown".

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bud { pub battery: Option<u8>, pub charging: bool, pub in_ear: bool, pub in_case: bool }

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Advert {
    pub model: u16,
    pub left: Bud,
    pub right: Bud,
    pub case: Option<u8>,
    pub case_charging: bool,
    /// None when the broadcasting earbud is not in the case and cannot know.
    pub lid_open: Option<bool>,
}

pub fn model_name(id: u16) -> Option<&'static str> {
    Some(match id {
        0x2002 => "AirPods (1st gen)",
        0x200F => "AirPods (2nd gen)",
        0x2013 => "AirPods (3rd gen)",
        0x2019 => "AirPods 4",
        0x201B => "AirPods 4 (ANC)",
        0x200E => "AirPods Pro",
        0x2014 => "AirPods Pro 2 (Lightning)",
        0x2024 => "AirPods Pro 2 (USB-C)",
        0x2027 => "AirPods Pro 3",
        0x200A => "AirPods Max (Lightning)",
        0x201F => "AirPods Max (USB-C)",
        _ => return None,
    })
}

/// Over-ear models have one battery and no charging case.
pub fn is_headset(id: u16) -> bool { matches!(id, 0x200A | 0x201F) }

/// Finds the AirPods message inside a manufacturer payload, which may pack several type/length blocks.
pub fn find(mut d: &[u8]) -> Option<&[u8]> {
    while d.len() >= 2 {
        if d[0] == 0x07 { return Some(d); }
        d = d.get(2 + d[1] as usize..)?;
    }
    None
}

/// True for the long, already-paired form that carries battery. Type 0x07 also has a shorter,
/// fully encrypted form (07 11 06 ...) with nothing readable in it.
pub fn has_battery(d: &[u8]) -> bool { d.len() >= 9 && d[0] == 0x07 && d[1] == 0x19 && d[2] == 0x01 }

fn level(n: u8) -> Option<u8> { (n <= 10).then_some(n * 10) }

pub fn parse(d: &[u8]) -> Option<Advert> {
    if d.len() < 9 || d[0] != 0x07 || d[2] != 0x01 { return None; }
    let model = u16::from_le_bytes([d[3], d[4]]);
    let st = d[5];
    let bit = |b: u8| st & (1 << b) != 0;
    let left_primary = bit(5);
    let this_in_case = bit(6);
    let both_in_case = bit(2);
    let one_in_case = bit(4);

    let (lo, hi) = (level(d[6] & 15), level(d[6] >> 4));
    let flags = d[7] >> 4;
    let (c0, c1) = (flags & 1 != 0, flags & 2 != 0);

    // Low nibble / flag 0 describe the primary (broadcasting) bud, the others its partner.
    // The ear bits trade places when the broadcaster sits in the case.
    let (e_primary, e_other) = if this_in_case { (bit(3), bit(1)) } else { (bit(1), bit(3)) };
    let primary = Bud { battery: lo, charging: c0, in_ear: e_primary,
        in_case: !e_primary && (c0 || this_in_case || both_in_case) };
    let other = Bud { battery: hi, charging: c1, in_ear: e_other,
        in_case: !e_other && (c1 || both_in_case || (one_in_case && !this_in_case)) };
    let (left, right) = if left_primary { (primary, other) } else { (other, primary) };

    Some(Advert {
        model, left, right,
        case: level(d[7] & 15),
        case_charging: flags & 4 != 0,
        lid_open: (this_in_case || both_in_case).then_some(d[8] & 8 == 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pkt(status: u8, pods: u8, fc: u8, lid: u8) -> Vec<u8> {
        let mut v = vec![0x07, 0x19, 0x01, 0x14, 0x20, status, pods, fc, lid, 0, 5];
        v.extend([0u8; 16]); v
    }
    #[test] fn left_primary_both_in_ear() {
        let a = parse(&pkt(0b0010_1010, 0x97, 0x0F, 0)).unwrap();
        assert_eq!(a.model, 0x2014);
        assert_eq!((a.left.battery, a.right.battery, a.case), (Some(70), Some(90), None));
        assert!(a.left.in_ear && a.right.in_ear && a.lid_open.is_none());
    }
    #[test] fn right_primary_flips_sides() {
        let a = parse(&pkt(0b0000_0010, 0x97, 0x15, 0)).unwrap();
        assert_eq!((a.left.battery, a.right.battery, a.case), (Some(90), Some(70), Some(50)));
        assert!(a.right.in_ear && !a.left.in_ear && a.right.charging && !a.left.charging);
    }
    #[test] fn in_case_lid() {
        let o = parse(&pkt(0b0111_0100, 0xAA, 0x73, 0x01)).unwrap();
        assert_eq!(o.lid_open, Some(true));
        assert!(o.left.in_case && o.right.in_case && o.case_charging && o.left.charging);
        assert_eq!(parse(&pkt(0b0111_0100, 0xAA, 0x73, 0x09)).unwrap().lid_open, Some(false));
    }
    #[test] fn rejects_other_packets() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0x10, 5, 1, 2, 3, 4, 5, 6, 7, 8]).is_none());
        let mut p = pkt(0, 0, 0, 0); p[2] = 0; assert!(parse(&p).is_none());
        assert_eq!(parse(&pkt(0, 0xFC, 0x0B, 0)).unwrap().left.battery, None);
    }
    #[test] fn finds_message_after_another_block() {
        let p = pkt(0x2A, 0x97, 0x0F, 0);
        let mut v = vec![0x10, 2, 0xAA, 0xBB]; v.extend(&p);
        assert_eq!(find(&v), Some(&p[..]));
        assert!(find(&[0x10, 9, 1]).is_none() && find(&[]).is_none());
    }
    #[test] fn short_form_is_not_battery() {
        assert!(!has_battery(&[0x07, 0x11, 0x06, 1, 2, 3, 4, 5, 6, 7]) && has_battery(&pkt(0, 0, 0, 0)));
    }
    #[test] fn never_panics() {
        for n in 0..40usize { for b in 0..=255u8 { let mut v = vec![b; n]; if n > 2 { v[0] = 7; v[2] = 1; } let _ = parse(&v); let _ = find(&v); } }
    }
}
