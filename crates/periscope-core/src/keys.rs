//! Keys by physical position, as USB HID usage codes.
//!
//! The viewer sends the key's position, not the character it types, so the
//! host's own layout decides what it means. This table turns a usage code into
//! the code each host OS injects. Keys not in the table are not sent.

/// A key the host can press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCodes {
    /// USB HID usage code, keyboard page.
    pub usage: u16,
    /// Windows virtual-key code.
    pub windows_vk: u16,
    /// macOS virtual key code (kVK_*), if the Mac has the key.
    pub mac_keycode: Option<u16>,
}

const fn k(usage: u16, windows_vk: u16, mac_keycode: u16) -> KeyCodes {
    KeyCodes {
        usage,
        windows_vk,
        mac_keycode: Some(mac_keycode),
    }
}

/// Every key periscope can send.
pub const KEYS: &[KeyCodes] = &[
    // Letters A to Z.
    k(0x04, 0x41, 0x00),
    k(0x05, 0x42, 0x0B),
    k(0x06, 0x43, 0x08),
    k(0x07, 0x44, 0x02),
    k(0x08, 0x45, 0x0E),
    k(0x09, 0x46, 0x03),
    k(0x0A, 0x47, 0x05),
    k(0x0B, 0x48, 0x04),
    k(0x0C, 0x49, 0x22),
    k(0x0D, 0x4A, 0x26),
    k(0x0E, 0x4B, 0x28),
    k(0x0F, 0x4C, 0x25),
    k(0x10, 0x4D, 0x2E),
    k(0x11, 0x4E, 0x2D),
    k(0x12, 0x4F, 0x1F),
    k(0x13, 0x50, 0x23),
    k(0x14, 0x51, 0x0C),
    k(0x15, 0x52, 0x0F),
    k(0x16, 0x53, 0x01),
    k(0x17, 0x54, 0x11),
    k(0x18, 0x55, 0x20),
    k(0x19, 0x56, 0x09),
    k(0x1A, 0x57, 0x0D),
    k(0x1B, 0x58, 0x07),
    k(0x1C, 0x59, 0x10),
    k(0x1D, 0x5A, 0x06),
    // Digits 1 to 9, then 0.
    k(0x1E, 0x31, 0x12),
    k(0x1F, 0x32, 0x13),
    k(0x20, 0x33, 0x14),
    k(0x21, 0x34, 0x15),
    k(0x22, 0x35, 0x17),
    k(0x23, 0x36, 0x16),
    k(0x24, 0x37, 0x1A),
    k(0x25, 0x38, 0x1C),
    k(0x26, 0x39, 0x19),
    k(0x27, 0x30, 0x1D),
    // Enter, Escape, Backspace, Tab, Space.
    k(0x28, 0x0D, 0x24),
    k(0x29, 0x1B, 0x35),
    k(0x2A, 0x08, 0x33),
    k(0x2B, 0x09, 0x30),
    k(0x2C, 0x20, 0x31),
    // - = [ ] \ ; ' ` , . /
    k(0x2D, 0xBD, 0x1B),
    k(0x2E, 0xBB, 0x18),
    k(0x2F, 0xDB, 0x21),
    k(0x30, 0xDD, 0x1E),
    k(0x31, 0xDC, 0x2A),
    k(0x33, 0xBA, 0x29),
    k(0x34, 0xDE, 0x27),
    k(0x35, 0xC0, 0x32),
    k(0x36, 0xBC, 0x2B),
    k(0x37, 0xBE, 0x2F),
    k(0x38, 0xBF, 0x2C),
    // Caps Lock.
    k(0x39, 0x14, 0x39),
    // F1 to F12.
    k(0x3A, 0x70, 0x7A),
    k(0x3B, 0x71, 0x78),
    k(0x3C, 0x72, 0x63),
    k(0x3D, 0x73, 0x76),
    k(0x3E, 0x74, 0x60),
    k(0x3F, 0x75, 0x61),
    k(0x40, 0x76, 0x62),
    k(0x41, 0x77, 0x64),
    k(0x42, 0x78, 0x65),
    k(0x43, 0x79, 0x6D),
    k(0x44, 0x7A, 0x67),
    k(0x45, 0x7B, 0x6F),
    // Print Screen has no Mac key.
    KeyCodes {
        usage: 0x46,
        windows_vk: 0x2C,
        mac_keycode: None,
    },
    // Insert (Help on a Mac), Home, Page Up, Delete, End, Page Down.
    k(0x49, 0x2D, 0x72),
    k(0x4A, 0x24, 0x73),
    k(0x4B, 0x21, 0x74),
    k(0x4C, 0x2E, 0x75),
    k(0x4D, 0x23, 0x77),
    k(0x4E, 0x22, 0x79),
    // Right, Left, Down, Up.
    k(0x4F, 0x27, 0x7C),
    k(0x50, 0x25, 0x7B),
    k(0x51, 0x28, 0x7D),
    k(0x52, 0x26, 0x7E),
    // Left Ctrl, Shift, Alt (Option), Meta (Windows, Command); then the right ones.
    k(0xE0, 0xA2, 0x3B),
    k(0xE1, 0xA0, 0x38),
    k(0xE2, 0xA4, 0x3A),
    k(0xE3, 0x5B, 0x37),
    k(0xE4, 0xA3, 0x3E),
    k(0xE5, 0xA1, 0x3C),
    k(0xE6, 0xA5, 0x3D),
    k(0xE7, 0x5C, 0x36),
];

/// The codes for a HID usage, or `None` if periscope does not send that key.
pub fn lookup(usage: u16) -> Option<&'static KeyCodes> {
    KEYS.iter().find(|key| key.usage == usage)
}

/// The system this was built for, as hosts announce it: `windows`,
/// `macos` or `linux`.
pub fn this_os() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// Whether the viewer swaps Control and the Windows or Command key: when one
/// side is a Mac and the other is not. Then Ctrl+C on a Windows viewer is
/// Command+C on a Mac host, and Command+C on a Mac viewer is Ctrl+C on a
/// Windows host.
pub fn swaps_control_and_command(viewer_os: &str, host_os: &str) -> bool {
    (viewer_os == "macos") != (host_os == "macos")
}

/// Control as the Windows or Command key and the other way round, left and
/// right; any other key as it is.
pub fn swap_control_and_command(usage: u16) -> u16 {
    match usage {
        0xE0 => 0xE3,
        0xE3 => 0xE0,
        0xE4 => 0xE7,
        0xE7 => 0xE4,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn no_code_appears_twice_in_the_key_table() {
        let mut usages = HashSet::new();
        let mut vks = HashSet::new();
        let mut macs = HashSet::new();
        for key in KEYS {
            assert!(usages.insert(key.usage), "usage {:#x} twice", key.usage);
            assert!(vks.insert(key.windows_vk), "vk {:#x} twice", key.windows_vk);
            if let Some(mac) = key.mac_keycode {
                assert!(macs.insert(mac), "mac keycode {mac:#x} twice");
            }
        }
    }

    #[test]
    fn lookup_finds_letters_and_refuses_unknown_keys() {
        assert_eq!(lookup(0x04).unwrap().windows_vk, u16::from(b'A'));
        assert_eq!(lookup(0x1D).unwrap().windows_vk, u16::from(b'Z'));
        assert!(lookup(0xFFFF).is_none());
    }

    #[test]
    fn control_and_command_swap_only_between_a_mac_and_another_system() {
        assert!(swaps_control_and_command("macos", "windows"));
        assert!(swaps_control_and_command("windows", "macos"));
        assert!(!swaps_control_and_command("windows", "windows"));
        assert!(!swaps_control_and_command("macos", "macos"));
        // Left Control and left Command, right Control and right Command.
        assert_eq!(swap_control_and_command(0xE0), 0xE3);
        assert_eq!(swap_control_and_command(0xE3), 0xE0);
        assert_eq!(swap_control_and_command(0xE4), 0xE7);
        assert_eq!(swap_control_and_command(0xE7), 0xE4);
        // C stays C, and Shift and Alt stay where they are.
        assert_eq!(swap_control_and_command(0x06), 0x06);
        assert_eq!(swap_control_and_command(0xE1), 0xE1);
        assert_eq!(swap_control_and_command(0xE2), 0xE2);
    }
}
