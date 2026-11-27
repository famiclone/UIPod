//! Deduplicated contiguous UTF-8 string arena (`u32` offset + `u16` length).
//!
//! Ensures 15,000 tracks share repeated Artist, Album, AlbumArtist, Genre, and Directory
//! strings once in a flat UTF-8 buffer (`< 2 MB` total RAM, single-pass UTF-8 validation on load).

use std::collections::HashMap;

/// Packed 6-byte (`u32` offset + `u16` length, alignment 1) reference into a `StringArena`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct StrRef([u8; 6]);

impl StrRef {
    pub const EMPTY: Self = Self([0; 6]);

    #[inline]
    pub const fn new(off: u32, len: u16) -> Self {
        let o = off.to_le_bytes();
        let l = len.to_le_bytes();
        Self([o[0], o[1], o[2], o[3], l[0], l[1]])
    }

    #[inline]
    pub const fn off(self) -> u32 {
        u32::from_le_bytes([self.0[0], self.0[1], self.0[2], self.0[3]])
    }

    #[inline]
    pub const fn len(self) -> u16 {
        u16::from_le_bytes([self.0[4], self.0[5]])
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn write_le(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }

    #[inline]
    pub fn read_le(src: &[u8]) -> Option<Self> {
        if src.len() < 6 {
            return None;
        }
        Some(Self([src[0], src[1], src[2], src[3], src[4], src[5]]))
    }
}

/// Immutable contiguous UTF-8 arena used by an active `LibraryIndex`.
#[derive(Debug, Clone, Default)]
pub struct StringArena {
    bytes: String,
}

impl StringArena {
    pub fn new() -> Self {
        Self {
            bytes: String::new(),
        }
    }

    /// Validates UTF-8 once across the entire serialized byte slice (`< 0.2 ms` for 250 KB).
    pub fn from_utf8_bytes(raw: Vec<u8>) -> Result<Self, &'static str> {
        let bytes = String::from_utf8(raw).map_err(|_| "Corrupt UTF-8 string arena")?;
        Ok(Self { bytes })
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_bytes()
    }

    #[inline]
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub fn validate_ref(&self, r: StrRef) -> bool {
        if r.len() == 0 {
            return true;
        }
        let start = r.off() as usize;
        let end = start.saturating_add(r.len() as usize);
        end <= self.bytes.len()
            && self.bytes.is_char_boundary(start)
            && self.bytes.is_char_boundary(end)
    }

    #[inline]
    pub fn get(&self, r: StrRef) -> &str {
        if r.len() == 0 {
            return "";
        }
        let start = r.off() as usize;
        let end = start.saturating_add(r.len() as usize);
        self.bytes.get(start..end).unwrap_or("")
    }
}

/// Deduplicating builder for `StringArena`.
#[derive(Default)]
pub struct StringArenaBuilder {
    bytes: String,
    interned: HashMap<String, StrRef>,
}

impl StringArenaBuilder {
    pub fn with_capacity(byte_cap: usize, str_cap: usize) -> Self {
        Self {
            bytes: String::with_capacity(byte_cap),
            interned: HashMap::with_capacity(str_cap),
        }
    }

    pub fn intern(&mut self, s: &str) -> StrRef {
        if s.is_empty() {
            return StrRef::EMPTY;
        }
        let truncated = truncate_utf8_boundary(s, u16::MAX as usize);
        if truncated.is_empty() {
            return StrRef::EMPTY;
        }
        if let Some(&existing) = self.interned.get(truncated) {
            return existing;
        }
        let off = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
        if off == u32::MAX {
            return StrRef::EMPTY;
        }
        let len = truncated.len() as u16;
        self.bytes.push_str(truncated);
        let sr = StrRef::new(off, len);
        self.interned.insert(truncated.to_string(), sr);
        sr
    }

    pub fn finish(self) -> StringArena {
        StringArena { bytes: self.bytes }
    }
}

fn truncate_utf8_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
