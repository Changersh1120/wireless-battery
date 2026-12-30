//! MCHOSE G3 (SinoWealth 258A:0138) wireless mouse on its 2.4 GHz receiver.
//!
//! Verified on real 258A:0138 ("SINO WEALTH Wireless Mouse") hardware. On interface 1, vendor
//! collection FF02:0002 (520-byte feature report 09), read-only status queries use `09 0C <cmd> <sub>`:
//!
//!   SetFeature 09 0C 07 00 ... -> GetFeature 09  ->  09 0C 07 00 .. .. .. .. LN ...
//!     LN (byte 8): 01 when the mouse is linked/online, 00 when off/asleep
//!   SetFeature 09 0C 09 01 ... -> GetFeature 09  ->  09 0C 09 01 .. .. .. .. LL ...
//!     LL (byte 8): battery level 1..=100 (%)
//!
//! Sending SetFeature before GetFeature is required after sleep/reboot (otherwise GetFeature
//! stalls with ERROR_GEN_FAILURE / 31). Read-only status queries only: nothing is written to
//! mouse flash or settings.
use crate::device::{DeviceKind, DeviceStatus, PollContext};
use crate::hid::{self, HidColl, HidDev};
use crate::util::sleep_ms;

const VID: u16 = 0x258A;
const PID: u16 = 0x0138;
const REPORT_ID: u8 = 0x09;
const MAGIC: u8 = 0x0C;
const CMD_LINK: [u8; 4] = [REPORT_ID, MAGIC, 0x07, 0x00];
const CMD_BATTERY: [u8; 4] = [REPORT_ID, MAGIC, 0x09, 0x01];
const FEAT_LEN: u16 = 520;
const KEY: &str = "mchose:g3:258a:0138";

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    /// Battery percentage (1..=100).
    Battery(i32),
    /// Receiver answered, but mouse is off or asleep.
    Away,
}

/// Decodes a link-status reply to `09 0C 07 00`: Some(true) online, Some(false) off/asleep.
pub fn parse_link(r: &[u8]) -> Option<bool> {
    (r.len() >= 9 && r[..4] == CMD_LINK).then(|| r[8] != 0)
}

/// Decodes a battery reply to `09 0C 09 01`: Some(level 1..=100).
pub fn parse_battery(r: &[u8]) -> Option<i32> {
    (r.len() >= 9 && r[..4] == CMD_BATTERY && (1..=100).contains(&r[8])).then(|| r[8] as i32)
}

/// Replaces generic SinoWealth receiver strings ("Wireless Mouse", "Gaming MS") with "MCHOSE G3".
pub fn display_name(product: &str) -> String {
    let p = product.trim();
    let lower = p.to_ascii_lowercase();
    let generic = p.is_empty()
        || lower == "wireless mouse"
        || lower == "gaming ms"
        || lower.contains("receiver")
        || lower.contains("2.4g");
    if generic { "MCHOSE G3".into() } else { p.to_string() }
}

fn ask(d: &HidDev, cmd: &[u8; 4]) -> Option<Vec<u8>> {
    if !d.set_feature(cmd) {
        return None;
    }
    sleep_ms(60);
    d.get_feature(REPORT_ID)
}

fn read(c: &HidColl) -> Option<Status> {
    let d = HidDev::open_feature_only(c)?;
    if let Some(linked) = ask(&d, &CMD_LINK).and_then(|r| parse_link(&r)) && !linked {
        return Some(Status::Away);
    }
    ask(&d, &CMD_BATTERY)
        .and_then(|r| parse_battery(&r))
        .map(Status::Battery)
}

pub fn poll(ctx: &mut PollContext) {
    if ctx.is_claimed(VID, PID) {
        return;
    }
    let colls = ctx.find(VID, PID, |c| {
        c.iface == 1 && c.page() == 0xFF02 && c.usage() == 0x0002 && c.feat_len() == FEAT_LEN
    });
    let Some((c, status)) = colls.iter().find_map(|c| read(c).map(|s| (c, s))) else {
        return;
    };
    let base = DeviceStatus {
        key: KEY.into(),
        name: display_name(&hid::product_string(c)),
        kind: DeviceKind::Mouse,
        via: "2.4 GHz receiver".into(),
        hw: Some((VID, PID)),
        grace_sec: 1800,
        ..Default::default()
    };
    let s = match status {
        Status::Battery(level) => DeviceStatus { percent: level, ..base },
        Status::Away => DeviceStatus { connected: false, ..base },
    };
    ctx.add(s, VID, PID);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_live_link_and_battery_frames() {
        // Real captures from 258A:0138: link=01 online, battery=0x3B (59%), 0x39 (57%), 0x3E (62%).
        assert_eq!(parse_link(&[0x09, 0x0C, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01]), Some(true));
        assert_eq!(parse_link(&[0x09, 0x0C, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]), Some(false));
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3B]), Some(59));
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x39]), Some(57));
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x01, 0x00, 0x01, 0x00, 0x64]), Some(100));
    }

    #[test]
    fn rejects_invalid_frames() {
        assert_eq!(parse_link(&[0x09, 0x0C, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3B]), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x65]), None);
        assert_eq!(parse_battery(&[0x05, 0x0C, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3E]), None);
        assert_eq!(parse_battery(&[0x09, 0x0C, 0x09]), None);
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(display_name("Wireless Mouse"), "MCHOSE G3");
        assert_eq!(display_name("Gaming MS "), "MCHOSE G3");
        assert_eq!(display_name(""), "MCHOSE G3");
        assert_eq!(display_name("MCHOSE G3 Pro"), "MCHOSE G3 Pro");
    }
}
