//! MCHOSE G3 (SinoWealth 258A:0138 receiver / 258A:0136 USB cable) wireless mouse.
//!
//! Verified on real 258A:0138 ("SINO WEALTH Wireless Mouse") and 258A:0136 ("G3 Gaming Mouse")
//! hardware, matching the SinoWealth 520-byte feature report 09 protocol (as also documented by
//! Voltide's EweadnA5ProProvider for the same 258A:0138 / 258A:0136 chipset). On interface 1,
//! vendor collection FF02:0002 (520-byte feature report 09):
//!
//!   SetFeature 09 0C 07 00 ...               -> GetFeature 09 -> 09 0C 07 00 .. .. .. .. LN ...
//!     LN (byte 8): 01 when linked over 2.4 GHz, 00 when off / asleep / switched to USB cable
//!   SetFeature 09 CS 09 01 01 SQ 01 00 ...   -> GetFeature 09 -> 09 CS 09 01 01 SQ 01 00 LL ...
//!     CS = sum(bytes 2..520) & 0xFF = (12 + SQ) & 0xFF
//!     LL (byte 8): 1..=100 battery %, or 0xFF while charging over external power
//!
//! When plugged into a PC USB port, the mouse switches off its 2.4 GHz radio and enumerates as
//! 258A:0136 ("G3 Gaming Mouse"). Its wired firmware does not report a live percentage over USB,
//! so the presence of 258A:0136 is reported as charging ("CHG") under the same device key so the
//! mouse stays visible with a green charging icon instead of disappearing.
use std::sync::atomic::{AtomicU8, Ordering};

use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::{self, HidColl, HidDev};
use crate::util::sleep_ms;

const VID: u16 = 0x258A;
const PID_RECEIVER: u16 = 0x0138;
const PID_CABLE: u16 = 0x0136;
const REPORT_ID: u8 = 0x09;
const CMD_LINK: [u8; 4] = [REPORT_ID, 0x0C, 0x07, 0x00];
const FEAT_LEN: u16 = 520;
const KEY: &str = "mchose:g3:258a:0138";

static SEQ: AtomicU8 = AtomicU8::new(1);

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// Battery percentage (1..=100) while discharging on 2.4 GHz.
    Battery(i32),
    /// Charging (0xFF over wireless external charger, or plugged into PC USB cable).
    Charging,
    /// Receiver answered, but mouse is off or asleep.
    Away,
}

/// Builds the checksummed 8-byte prefix of the 520-byte GetPower query (rest zero-padded).
pub fn power_request(seq: u8) -> [u8; 8] {
    let checksum = 12u8.wrapping_add(seq);
    [REPORT_ID, checksum, 0x09, 0x01, 0x01, seq, 0x01, 0x00]
}

/// Decodes a link-status reply to `09 0C 07 00`: Some(true) online, Some(false) off/asleep.
pub fn parse_link(r: &[u8]) -> Option<bool> {
    (r.len() >= 9 && r[..4] == CMD_LINK).then(|| r[8] != 0)
}

/// Decodes a battery reply to `power_request(seq)`: Battery(1..=100) or Charging (0xFF).
pub fn parse_battery(r: &[u8], seq: u8) -> Option<Status> {
    if r.len() < 9 || r[0] != REPORT_ID || r[2] != 0x09 || r[3] != 0x01 || r[4] != 0x01 || r[5] != seq || r[6] != 0x01 || r[7] != 0x00 {
        return None;
    }
    match r[8] {
        0xFF => Some(Status::Charging),
        1..=100 => Some(Status::Battery(r[8] as i32)),
        _ => None,
    }
}

/// Replaces generic SinoWealth receiver strings ("Wireless Mouse", "Gaming MS", "G3 Gaming Mouse") with "MCHOSE G3".
pub fn display_name(product: &str) -> String {
    let p = product.trim();
    let lower = p.to_ascii_lowercase();
    let generic = p.is_empty()
        || lower == "wireless mouse"
        || lower == "gaming ms"
        || lower == "g3 gaming mouse"
        || lower.contains("receiver")
        || lower.contains("2.4g");
    if generic { "MCHOSE G3".into() } else { p.to_string() }
}

fn ask(d: &HidDev, cmd: &[u8]) -> Option<Vec<u8>> {
    if !d.set_feature(cmd) {
        return None;
    }
    sleep_ms(80);
    d.get_feature(REPORT_ID)
}

fn read_receiver(c: &HidColl) -> Option<Status> {
    let d = HidDev::open_feature_only(c)?;
    if let Some(linked) = ask(&d, &CMD_LINK).and_then(|r| parse_link(&r)) && !linked {
        return Some(Status::Away);
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    ask(&d, &power_request(seq)).and_then(|r| parse_battery(&r, seq))
}

fn is_vendor_520(c: &HidColl) -> bool {
    c.iface == 1 && c.page() == 0xFF02 && c.usage() == 0x0002 && c.feat_len() == FEAT_LEN
}

pub fn poll(ctx: &mut PollContext) {
    let cable_colls = if ctx.is_claimed(VID, PID_CABLE) {
        Vec::new()
    } else {
        ctx.find(VID, PID_CABLE, is_vendor_520)
    };
    let rx_colls = if ctx.is_claimed(VID, PID_RECEIVER) {
        Vec::new()
    } else {
        ctx.find(VID, PID_RECEIVER, is_vendor_520)
    };

    // Wired USB cable connected: mouse switches off 2.4 GHz radio and charges via USB.
    if let Some(c) = cable_colls.first() {
        let s = DeviceStatus {
            key: KEY.into(),
            name: display_name(&hid::product_string(c)),
            kind: DeviceKind::Mouse,
            via: "USB cable".into(),
            percent: -1,
            level_text: "CHG".into(),
            charging: true,
            detail: "charging".into(),
            hw: Some((VID, PID_CABLE)),
            grace_sec: 1800,
            ..Default::default()
        };
        ctx.add(s, VID, PID_CABLE);
        if !rx_colls.is_empty() {
            ctx.claim(VID, PID_RECEIVER);
        }
        return;
    }

    let Some((c, status)) = rx_colls.iter().find_map(|c| read_receiver(c).map(|s| (c, s))) else {
        return;
    };
    let base = DeviceStatus {
        key: KEY.into(),
        name: display_name(&hid::product_string(c)),
        kind: DeviceKind::Mouse,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, PID_RECEIVER)),
        grace_sec: 1800,
        ..Default::default()
    };
    let s = match status {
        Status::Battery(level) => DeviceStatus { percent: level, ..base },
        Status::Charging => DeviceStatus {
            percent: -1,
            level_text: "CHG".into(),
            charging: true,
            detail: "charging".into(),
            ..base
        },
        Status::Away => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, PID_RECEIVER);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_checksummed_power_request() {
        assert_eq!(power_request(0), [0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00]);
        assert_eq!(power_request(1), [0x09, 0x0D, 0x09, 0x01, 0x01, 0x01, 0x01, 0x00]);
        assert_eq!(power_request(2), [0x09, 0x0E, 0x09, 0x01, 0x01, 0x02, 0x01, 0x00]);
    }

    #[test]
    fn decodes_live_link_and_battery_frames() {
        // Real captures from 258A:0138: link=01 online, 00 offline; battery=0x3B (59%), 0xFF charging.
        assert_eq!(parse_link(&[0x09, 0x0C, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01]), Some(true));
        assert_eq!(parse_link(&[0x09, 0x0C, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]), Some(false));
        assert_eq!(parse_battery(&[0x09, 0x0D, 0x09, 0x01, 0x01, 0x01, 0x01, 0x00, 0x3B], 1), Some(Status::Battery(59)));
        assert_eq!(parse_battery(&[0x09, 0x0E, 0x09, 0x01, 0x01, 0x02, 0x01, 0x00, 0xFF], 2), Some(Status::Charging));
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x64], 0), Some(Status::Battery(100)));
    }

    #[test]
    fn rejects_invalid_and_mismatched_seq_frames() {
        assert_eq!(parse_link(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x3B]), None);
        assert_eq!(parse_battery(&[0x09, 0x0D, 0x09, 0x01, 0x01, 0x01, 0x01, 0x00, 0x3B], 2), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x00], 0), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x65], 0), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04], 0), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09], 0), None);
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(display_name("Wireless Mouse"), "MCHOSE G3");
        assert_eq!(display_name("Gaming MS "), "MCHOSE G3");
        assert_eq!(display_name("G3 Gaming Mouse"), "MCHOSE G3");
        assert_eq!(display_name(""), "MCHOSE G3");
        assert_eq!(display_name("MCHOSE G3 Pro"), "MCHOSE G3 Pro");
    }
}
