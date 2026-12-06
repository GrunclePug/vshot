//! Pure-Rust XKB keymap compilation and keysym lookup via `kbvm`.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use anyhow::{Context, Result, bail};
use kbvm::lookup::LookupTable;
use kbvm::xkb::Context as XkbContext;
use kbvm::xkb::diagnostic::WriteToLog;
use kbvm::{Components, GroupIndex, Keycode, ModifierMask};

const MAX_KEYMAP_BYTES: usize = 64 * 1024 * 1024;

/// Translates Wayland evdev keycodes and modifier state into X11/XKB keysyms.
pub struct Keymap {
    context: XkbContext,
    table: Option<LookupTable>,
    components: Components,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new()
    }
}

impl Keymap {
    /// Creates an empty keymap state ready to accept a compositor keymap.
    pub fn new() -> Self {
        Self {
            context: XkbContext::default(),
            table: None,
            components: Components::default(),
        }
    }

    /// Loads an XKB text keymap from a Wayland `wl_keyboard.keymap` file descriptor.
    ///
    /// Reads via positional `pread` (`FileExt::read_at`) so the open file description's
    /// shared cursor is never modified.
    ///
    /// # Errors
    ///
    /// Returns an error if reading the descriptor fails, the keymap is empty, or XKB
    /// compilation fails.
    pub fn load_fd(&mut self, fd: OwnedFd, size: u32) -> Result<()> {
        let len = usize::try_from(size).context("keymap size overflows usize")?;
        if len == 0 {
            bail!("empty keymap");
        }
        if len > MAX_KEYMAP_BYTES {
            bail!("keymap size {len} exceeds maximum allowed");
        }
        let file = File::from(fd);
        let mut buf = vec![0u8; len];
        let mut offset = 0usize;
        while offset < len {
            let file_offset = u64::try_from(offset).context("keymap offset overflows u64")?;
            match file.read_at(&mut buf[offset..], file_offset) {
                Ok(0) => break,
                Ok(n) => offset += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err).context("read keymap fd"),
            }
        }
        self.load_bytes(&buf[..offset])
    }

    /// Compiles an XKB text keymap from raw bytes (trimming any trailing NUL terminator).
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer is empty or fails to compile.
    pub fn load_bytes(&mut self, raw: &[u8]) -> Result<()> {
        let data = match raw.iter().position(|&b| b == 0) {
            Some(nul) => &raw[..nul],
            None => raw,
        };
        if data.is_empty() {
            bail!("empty keymap");
        }
        let keymap = self
            .context
            .keymap_from_bytes(WriteToLog, None, data)
            .map_err(|_| anyhow::anyhow!("could not compile keymap"))?;
        self.table = Some(keymap.to_builder().build_lookup_table());
        Ok(())
    }

    /// Updates the active modifier masks and layout group from `wl_keyboard.modifiers`.
    pub fn set_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        self.components.mods_pressed = ModifierMask(depressed);
        self.components.mods_latched = ModifierMask(latched);
        self.components.mods_locked = ModifierMask(locked);
        self.components.group_locked = GroupIndex(group);
        self.components.update_effective();
    }

    /// Looks up the primary keysym for a Linux evdev keycode under the current modifiers.
    pub fn keysym(&self, evdev_key: u32) -> Option<u32> {
        let table = self.table.as_ref()?;
        let keycode = Keycode::from_evdev(evdev_key);
        table
            .lookup(self.components.group, self.components.mods, keycode)
            .into_iter()
            .next()
            .map(|props| props.keysym().0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::KEY_ESCAPE;

    const MINIMAL_KEYMAP: &[u8] = br#"
xkb_keymap {
    xkb_keycodes "test" {
        minimum = 8;
        maximum = 255;
        <ESC>  = 9;
        <AD06> = 29;
        <AC10> = 47;
        <LFSH> = 50;
    };
    xkb_types "test" {
        type "TWO_LEVEL" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
        };
    };
    xkb_compatibility "test" {};
    xkb_symbols "test" {
        key <ESC>  { [ Escape ] };
        key <AD06> { [ y, Y ] };
        key <AC10> { [ semicolon, colon ] };
        key <LFSH> { [ Shift_L ] };
        modifier_map Shift { <LFSH> };
    };
};
"#;

    #[test]
    fn compiles_keymap_and_resolves_shifted_keysyms() {
        let mut km = Keymap::new();
        assert_eq!(km.keysym(1), None);

        let mut with_nul = MINIMAL_KEYMAP.to_vec();
        with_nul.push(0);
        km.load_bytes(&with_nul).unwrap();

        // evdev 1 + 8 = 9 (<ESC>)
        assert_eq!(km.keysym(1), Some(KEY_ESCAPE));
        // evdev 21 + 8 = 29 (<AD06> = y)
        assert_eq!(km.keysym(21), Some(u32::from(b'y')));
        // evdev 39 + 8 = 47 (<AC10> = ; / :)
        assert_eq!(km.keysym(39), Some(u32::from(b';')));

        // Apply Shift modifier (bit 0 = 1) -> ':'
        km.set_modifiers(1, 0, 0, 0);
        assert_eq!(km.keysym(39), Some(u32::from(b':')));
        assert_eq!(km.keysym(21), Some(u32::from(b'Y')));
    }

    #[test]
    fn rejects_empty_keymap() {
        let mut km = Keymap::new();
        assert!(km.load_bytes(&[]).is_err());
        assert!(km.load_bytes(&[0, 0]).is_err());
    }
}
