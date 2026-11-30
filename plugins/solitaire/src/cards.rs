//! Core 52-card types, deterministic PRNG shuffle, wrap-around rank adjacency,
//! and compact binary serialization helpers for `Solitaire`.

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Suit {
    Spades = 0,
    Hearts = 1,
    Clubs = 2,
    Diamonds = 3,
}

impl Suit {
    pub const ALL: [Suit; 4] = [Suit::Spades, Suit::Hearts, Suit::Clubs, Suit::Diamonds];

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Spades),
            1 => Some(Self::Hearts),
            2 => Some(Self::Clubs),
            3 => Some(Self::Diamonds),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_red(self) -> bool {
        matches!(self, Self::Hearts | Self::Diamonds)
    }

    #[inline]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Spades => "♠",
            Self::Hearts => "♥",
            Self::Clubs => "♣",
            Self::Diamonds => "♦",
        }
    }
}

/// Compact playing card encoded as `0..52` (`suit * 13 + (rank - 1)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Card(pub u8);

impl Card {
    #[inline]
    pub const fn new(suit: Suit, rank: u8) -> Self {
        debug_assert!(rank >= 1 && rank <= 13);
        Self((suit as u8) * 13 + (rank - 1))
    }

    #[inline]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        if raw < 52 {
            Some(Self(raw))
        } else {
            None
        }
    }

    #[inline]
    pub const fn suit(self) -> Suit {
        match self.0 / 13 {
            0 => Suit::Spades,
            1 => Suit::Hearts,
            2 => Suit::Clubs,
            _ => Suit::Diamonds,
        }
    }

    /// `1 = Ace`, `2..=10`, `11 = Jack`, `12 = Queen`, `13 = King`.
    #[inline]
    pub const fn rank(self) -> u8 {
        (self.0 % 13) + 1
    }

    #[inline]
    pub const fn is_red(self) -> bool {
        self.suit().is_red()
    }

    #[inline]
    pub const fn rank_str(self) -> &'static str {
        match self.rank() {
            1 => "A",
            2 => "2",
            3 => "3",
            4 => "4",
            5 => "5",
            6 => "6",
            7 => "7",
            8 => "8",
            9 => "9",
            10 => "10",
            11 => "J",
            12 => "Q",
            _ => "K",
        }
    }
}

/// Returns `true` if `a` and `b` are adjacent ranks with `King <-> Ace` wrap-around (`K <-> A <-> 2`).
#[inline]
pub const fn ranks_adjacent_wrap(a: u8, b: u8) -> bool {
    let diff = (a as i8 - b as i8).abs();
    diff == 1 || (a == 1 && b == 13) || (a == 13 && b == 1)
}

/// Deterministic 64-bit SplitMix64 generator.
#[derive(Clone, Copy, Debug)]
pub struct Rng64(pub u64);

impl Rng64 {
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

/// Produces a Fisher-Yates shuffled standard 52-card deck.
pub fn shuffled_deck(seed: u64) -> [Card; 52] {
    let mut deck = [Card(0); 52];
    for (i, slot) in deck.iter_mut().enumerate() {
        *slot = Card(i as u8);
    }
    let mut rng = Rng64::new(seed);
    for i in (1..52).rev() {
        let j = rng.gen_range(i + 1);
        deck.swap(i, j);
    }
    deck
}

/* ---- Compact Binary Serialization Primitives ---- */

pub struct BinWriter {
    pub buf: Vec<u8>,
}

impl BinWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    pub fn bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn cards(&mut self, list: &[Card]) {
        self.u8(list.len() as u8);
        for c in list {
            self.u8(c.0);
        }
    }
}

pub struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    pub fn bool(&mut self) -> Option<bool> {
        Some(self.u8()? != 0)
    }

    #[inline]
    pub fn u16(&mut self) -> Option<u16> {
        let s = self.data.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }

    #[inline]
    pub fn u32(&mut self) -> Option<u32> {
        let s = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    #[inline]
    pub fn u64(&mut self) -> Option<u64> {
        let s = self.data.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(s);
        Some(u64::from_le_bytes(arr))
    }

    pub fn cards(&mut self, max_len: usize) -> Option<Vec<Card>> {
        let n = self.u8()? as usize;
        if n > max_len {
            return None;
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(Card::from_raw(self.u8()?)?);
        }
        Some(out)
    }

    pub fn take_magic(&mut self, magic: &[u8; 4]) -> bool {
        if self.data.get(self.pos..self.pos + 4) == Some(magic.as_slice()) {
            self.pos += 4;
            true
        } else {
            false
        }
    }
}
