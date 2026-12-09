//! Save states: a snapshot of every chip at one instant, so you can jump back to it later.
//!
//! A save state is a long list of named values: "cpu.a", "bus.ppu.vram", "bus.apu.bus.dsp.regs"
//! and so on. Each chip lists its own values in its `Save::state` function (look for
//! `impl Save for` in the other files). That ONE function is used both for saving and for
//! loading, so the two can never get out of step with each other.
//!
//! THE PROMISE: a save state made by any Mode7 version loads in every later version.
//! - Everything is stored by name, so when a chip gets a new value, old states simply don't
//!   have it, and it keeps the value it already had. Nothing breaks.
//! - If a value is ever renamed, moved, or changes what it means, bump `VERSION` and add an
//!   upgrade step to `MIGRATIONS` (the step for version 1 turns a version 1 state into a
//!   version 2 state). Old states are upgraded, never refused.
//! - tests/save_states.rs keeps a version 1 state file forever, and fails if it stops
//!   loading cleanly (every value in it is still used, and the game picks up where it was).
//!
//! The ROM itself isn't in the state (it never changes, and it's already in the game file),
//! and neither is sound that already went to the speakers.
//!
//! The file: "MODE7ST" + a version number, then the list, squeezed smaller with
//! "run-length encoding" (a run of the same byte, like 4000 zeros, is stored as one byte
//! plus how many times it repeats; video memory and RAM are full of runs like that).

use std::collections::BTreeMap;

/// The newest save state version this Mode7 writes.
pub const VERSION: u32 = 1;

/// Upgrade steps. `MIGRATIONS[0]` turns a version 1 state into version 2, and so on.
/// (There aren't any yet: version 1 is the first.)
type Migration = fn(&mut BTreeMap<String, Vec<u8>>);
const MIGRATIONS: &[Migration] = &[];

/// The first bytes of every save state file.
const MAGIC: &[u8; 7] = b"MODE7ST";

/// Something that has values to save: a chip, or a part of one.
pub trait Save {
    /// List every value, by name: `s.val("a", &mut self.a)`, or many at once with the
    /// `save_fields!` shortcut. Parts with their own values go in with `s.sub`.
    fn state(&mut self, s: &mut State);
}

/// One saved value: a number, a true/false, a list of numbers...
/// `put` adds its bytes to the end of `out`; `take` reads them back from the front of `input`.
pub trait Value {
    fn put(&self, out: &mut Vec<u8>);
    fn take(&mut self, input: &mut &[u8]) -> Option<()>;
}

/// Take `n` bytes off the front.
fn bytes<'a>(input: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if input.len() < n { return None; }
    let (a, b) = input.split_at(n);
    *input = b;
    Some(a)
}

// Numbers are stored "little-endian" (lowest byte first), at their own size.
macro_rules! number_value {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn put(&self, out: &mut Vec<u8>) { out.extend_from_slice(&self.to_le_bytes()); }
            fn take(&mut self, input: &mut &[u8]) -> Option<()> {
                let b = bytes(input, std::mem::size_of::<$t>())?;
                *self = <$t>::from_le_bytes(b.try_into().ok()?);
                Some(())
            }
        }
    )*};
}
number_value!(u8, u16, u32, u64, i8, i16, i32, i64);

/// `usize` is 4 or 8 bytes depending on the computer, so it's always saved as 8.
impl Value for usize {
    fn put(&self, out: &mut Vec<u8>) { (*self as u64).put(out); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        let mut v = 0u64;
        v.take(input)?;
        *self = usize::try_from(v).ok()?;
        Some(())
    }
}

impl Value for bool {
    fn put(&self, out: &mut Vec<u8>) { out.push(*self as u8); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        *self = match bytes(input, 1)?[0] { 0 => false, 1 => true, _ => return None };
        Some(())
    }
}

/// A fixed-size list: each item, one after another.
impl<T: Value, const N: usize> Value for [T; N] {
    fn put(&self, out: &mut Vec<u8>) { for x in self { x.put(out); } }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        for x in self.iter_mut() { x.take(input)?; }
        Some(())
    }
}

/// A list that can be any size: how many items, then the items.
impl<T: Value + Default + Clone> Value for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        for x in self { x.put(out); }
    }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        let mut n = 0u32;
        n.take(input)?;
        let n = n as usize;
        // (don't make a huge list out of a broken file)
        if n > input.len() { return None; }
        self.clear();
        self.resize(n, T::default());
        for x in self.iter_mut() { x.take(input)?; }
        Some(())
    }
}

impl<T: Value + ?Sized> Value for Box<T> {
    fn put(&self, out: &mut Vec<u8>) { (**self).put(out); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> { (**self).take(input) }
}

/// Maybe a value: 0 for "nothing", or 1 and then the value.
impl<T: Value + Default> Value for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            None => out.push(0),
            Some(v) => { out.push(1); v.put(out); }
        }
    }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> {
        *self = match bytes(input, 1)?[0] {
            0 => None,
            1 => { let mut v = T::default(); v.take(input)?; Some(v) }
            _ => return None,
        };
        Some(())
    }
}

impl<A: Value, B: Value> Value for (A, B) {
    fn put(&self, out: &mut Vec<u8>) { self.0.put(out); self.1.put(out); }
    fn take(&mut self, input: &mut &[u8]) -> Option<()> { self.0.take(input)?; self.1.take(input) }
}

/// List a bunch of fields at once: `save_fields!(s, self, a, x, y)` is the same as
/// `s.val("a", &mut self.a); s.val("x", &mut self.x); s.val("y", &mut self.y);`
#[macro_export]
macro_rules! save_fields {
    ($s:expr, $obj:expr, $($f:ident),* $(,)?) => {
        $( $s.val(stringify!($f), &mut $obj.$f); )*
    };
}

/// A save state being made (saving) or being put back (loading).
pub struct State {
    saving: bool,
    /// Where we are, like "bus.ppu." (the names of the parts we're inside).
    prefix: String,
    values: BTreeMap<String, Vec<u8>>,
    /// Loading: names that were asked for and used.
    used: Vec<String>,
    /// Loading: names whose bytes didn't make sense.
    broken: Vec<String>,
    /// Leave out the finished picture (rewind keeps lots of states and doesn't need it).
    pub without_picture: bool,
}

impl State {
    /// Start an empty save state.
    pub fn for_saving() -> State {
        State { saving: true, prefix: String::new(), values: BTreeMap::new(), used: Vec::new(), broken: Vec::new(), without_picture: false }
    }

    /// Start putting a save state back (from `State::from_bytes`).
    fn for_loading(values: BTreeMap<String, Vec<u8>>) -> State {
        State { saving: false, prefix: String::new(), values, used: Vec::new(), broken: Vec::new(), without_picture: false }
    }

    pub fn is_saving(&self) -> bool { self.saving }

    /// Save (or load) one value by name.
    pub fn val<T: Value + ?Sized>(&mut self, name: &str, v: &mut T) {
        let key = format!("{}{name}", self.prefix);
        if self.saving {
            let mut out = Vec::new();
            v.put(&mut out);
            self.values.insert(key, out);
        } else if let Some(b) = self.values.get(&key) {
            let mut input = &b[..];
            if v.take(&mut input).is_none() || !input.is_empty() {
                self.broken.push(key.clone());
            }
            self.used.push(key);
        }
        // (loading, but the state doesn't have it: it's from an older Mode7, so the value
        // stays as it is)
    }

    /// A part with its own values, saved under "name.".
    pub fn sub<T: Save + ?Sized>(&mut self, name: &str, part: &mut T) {
        let len = self.prefix.len();
        self.prefix.push_str(name);
        self.prefix.push('.');
        part.state(self);
        self.prefix.truncate(len);
    }

    /// A list of parts, saved as "name.0.", "name.1."...
    pub fn subs<T: Save>(&mut self, name: &str, parts: &mut [T]) {
        for (i, part) in parts.iter_mut().enumerate() {
            self.sub(&format!("{name}.{i}"), part);
        }
    }

    /// Is there a value with this name? (Saving: always yes.)
    pub fn has(&self, name: &str) -> bool {
        self.saving || self.values.contains_key(&format!("{}{name}", self.prefix))
    }

    /// The finished save state file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::new();
        (self.values.len() as u32).put(&mut body);
        for (k, v) in &self.values {
            (k.len() as u16).put(&mut body);
            body.extend_from_slice(k.as_bytes());
            (v.len() as u32).put(&mut body);
            body.extend_from_slice(v);
        }
        let mut out = MAGIC.to_vec();
        VERSION.put(&mut out);
        out.extend(rle_pack(&body));
        out
    }

    /// Read a save state file (upgrading it if it's from an older version).
    pub fn from_bytes(data: &[u8]) -> Result<State, String> {
        let not_a_state = || "that file isn't a Mode7 save state".to_string();
        if data.len() < 11 || &data[..7] != MAGIC { return Err(not_a_state()); }
        let mut input = &data[7..];
        let mut version = 0u32;
        version.take(&mut input).ok_or_else(not_a_state)?;
        if version > VERSION {
            return Err(format!("that save state is from a newer Mode7 (version {version}); update Mode7 to load it"));
        }
        if version == 0 { return Err(not_a_state()); }
        let body = rle_unpack(input).ok_or_else(not_a_state)?;
        let mut input = &body[..];
        let mut values = BTreeMap::new();
        let mut count = 0u32;
        count.take(&mut input).ok_or_else(not_a_state)?;
        for _ in 0..count {
            let mut klen = 0u16;
            klen.take(&mut input).ok_or_else(not_a_state)?;
            let key = String::from_utf8(bytes(&mut input, klen as usize).ok_or_else(not_a_state)?.to_vec()).map_err(|_| not_a_state())?;
            let mut vlen = 0u32;
            vlen.take(&mut input).ok_or_else(not_a_state)?;
            let v = bytes(&mut input, vlen as usize).ok_or_else(not_a_state)?.to_vec();
            values.insert(key, v);
        }
        // Upgrade old versions one step at a time.
        for step in &MIGRATIONS[(version - 1) as usize..] {
            step(&mut values);
        }
        Ok(State::for_loading(values))
    }

    /// After loading: names in the file that nothing asked for. In a state from this
    /// version there should be none. (If there are, a value was renamed or removed without
    /// a migration step, and the test in tests/save_states.rs catches it.)
    pub fn unused(&self) -> Vec<String> {
        self.values.keys().filter(|k| !self.used.contains(k)).cloned().collect()
    }

    /// After loading: values whose bytes didn't make sense (a damaged file).
    pub fn broken(&self) -> &[String] { &self.broken }

    /// Look at one saved value's bytes (for tests and for checking which game a state is for).
    pub fn raw(&self, name: &str) -> Option<&[u8]> { self.values.get(name).map(|v| &v[..]) }
}

/// Squeeze runs of the same byte. Each piece is either
///   0..=127 then that many+1 bytes copied as they are, or
///   128..=255 then one byte repeated (n-128+3) times (3 to 130).
fn rle_pack(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4);
    let mut i = 0;
    let mut literal_start = 0;
    let flush = |out: &mut Vec<u8>, from: usize, to: usize| {
        for chunk in data[from..to].chunks(128) {
            out.push((chunk.len() - 1) as u8);
            out.extend_from_slice(chunk);
        }
    };
    while i < data.len() {
        let b = data[i];
        let mut run = 1;
        while i + run < data.len() && data[i + run] == b && run < 130 { run += 1; }
        if run >= 3 {
            flush(&mut out, literal_start, i);
            out.push((run - 3 + 128) as u8);
            out.push(b);
            i += run;
            literal_start = i;
        } else {
            i += run;
        }
    }
    flush(&mut out, literal_start, data.len());
    out
}

fn rle_unpack(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 4);
    while let Some((&n, rest)) = input.split_first() {
        input = rest;
        if n < 128 {
            out.extend_from_slice(bytes(&mut input, n as usize + 1)?);
        } else {
            let b = bytes(&mut input, 1)?[0];
            out.extend(std::iter::repeat_n(b, n as usize - 128 + 3));
        }
    }
    Some(out)
}

/// What went wrong putting a state back.
pub fn load_into<T: Save>(target: &mut T, data: &[u8]) -> Result<State, String> {
    let mut s = State::from_bytes(data)?;
    target.state(&mut s);
    if !s.broken.is_empty() {
        return Err(format!("that save state is damaged ({} values don't make sense, like {})", s.broken.len(), s.broken[0]));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Thing { a: u8, b: u16, c: bool, d: [i32; 3], e: Vec<u8>, f: Option<u64> }
    impl Save for Thing {
        fn state(&mut self, s: &mut State) { save_fields!(s, self, a, b, c, d, e, f); }
    }
    struct Outer { x: u32, inner: Thing }
    impl Save for Outer {
        fn state(&mut self, s: &mut State) { save_fields!(s, self, x); s.sub("inner", &mut self.inner); }
    }
    fn thing() -> Outer {
        Outer { x: 7, inner: Thing { a: 1, b: 0x1234, c: true, d: [-5, 6, 7], e: vec![0; 5000], f: Some(99) } }
    }

    #[test]
    fn round_trip() {
        let mut a = thing();
        let mut s = State::for_saving();
        a.state(&mut s);
        let bytes = s.to_bytes();
        assert!(bytes.len() < 300, "5000 zeros should squeeze down: {}", bytes.len());
        let mut b = Outer { x: 0, inner: Thing { a: 0, b: 0, c: false, d: [0; 3], e: vec![], f: None } };
        let s = load_into(&mut b, &bytes).unwrap();
        assert!(s.unused().is_empty());
        assert_eq!((b.x, b.inner.a, b.inner.b, b.inner.c, b.inner.d, b.inner.e.len(), b.inner.f), (7, 1, 0x1234, true, [-5, 6, 7], 5000, Some(99)));
    }

    #[test]
    fn missing_values_keep_their_value_and_extra_ones_are_reported() {
        let mut s = State::for_saving();
        s.val("x", &mut 5u32);
        s.val("gone", &mut 1u8);
        let bytes = s.to_bytes();
        let mut b = thing();
        b.inner.a = 42;
        let s = load_into(&mut b, &bytes).unwrap();
        assert_eq!(b.x, 5);
        assert_eq!(b.inner.a, 42, "not in the state, so it stays");
        assert_eq!(s.unused(), vec!["gone".to_string()]);
    }

    #[test]
    fn refuses_junk_and_newer_versions() {
        assert!(State::from_bytes(b"hello there").is_err());
        let mut newer = MAGIC.to_vec();
        (VERSION + 1).put(&mut newer);
        assert!(State::from_bytes(&newer).err().unwrap().contains("newer"));
    }

    #[test]
    fn rle() {
        for data in [vec![], vec![1], vec![1, 1], vec![1, 1, 1], vec![7; 1000], (0..=255u8).cycle().take(3000).collect()] {
            assert_eq!(rle_unpack(&rle_pack(&data)).unwrap(), data);
        }
    }
}
