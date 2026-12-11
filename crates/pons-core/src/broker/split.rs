//! Values longer than one keychain item holds, kept as numbered parts (L145).
//!
//! A keychain item has a size limit on some backends: on macOS Pons writes
//! through `security -i`, whose 4095-byte lines hold about 1,990 bytes of a
//! hex-encoded value, and a Windows credential holds 2560 bytes. A longer
//! value is kept as parts, with the item under the value's own name (the
//! *head*) holding a manifest instead of the value:
//!
//! ```text
//! KEY      pons-split:1 slot=a parts=3 bytes=4500 sha256=<hex of the value's hash>
//! KEY#a1   the first part
//! KEY#a2   the second
//! KEY#a3   the third
//! ```
//!
//! Parts go in one of two slots, `a` and `b`. A write puts the new parts in
//! the slot the head doesn't name, then switches the head (one item write),
//! then removes the old slot's parts. Whenever it stops, the head names
//! either the old parts, untouched, or the new ones, complete: never a mix.
//! The manifest's length and hash are checked on every read as well, so
//! parts changed or lost by anything else read as damaged, never as a
//! value.
//!
//! A value that fits one item is stored as it always was, in one item under
//! its name, so existing secrets are unchanged. Parts are numbered from 1
//! and kept contiguous (written upward, removed downward), so "the parts
//! there are" is found by reading upward until one is missing.
//!
//! No error here holds a value, a part or a hash; the backends' own errors
//! are scrubbed of the part they were given.

use super::without_value;

/// What the head holds for a split value starts with this. A value that
/// itself starts with it is always split, so a head starting with it is
/// always a manifest.
pub(super) const SPLIT_PREFIX: &str = "pons-split:";

/// The longest value Pons keeps, in bytes. Anything longer is refused before
/// the keychain is touched: no secret is that long, and on macOS each part
/// is a process.
pub const MAX_VALUE_LEN: usize = 64 * 1024;

/// The most parts a manifest may name (a damaged one can't send a read or a
/// delete round a long loop).
const MAX_PARTS: usize = 512;

/// One keychain item at a time: what each backend does by itself.
pub(super) trait Items {
    /// The longest value one item under `account` holds, in bytes.
    fn item_max(&self, account: &str) -> usize;
    fn store_item(&self, account: &str, value: &str) -> Result<(), String>;
    fn fetch_item(&self, account: &str) -> Result<Option<String>, String>;
    /// Missing is fine.
    fn delete_item(&self, account: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    A,
    B,
}

impl Slot {
    fn letter(self) -> char {
        match self {
            Slot::A => 'a',
            Slot::B => 'b',
        }
    }

    fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }
}

/// Part `i` (from 1) of `name` in `slot`. Names never contain `#`: secret
/// names are environment variable names, and Pons's own accounts
/// (`pasted:…`, `cloud:…`, …) don't use it.
fn part(name: &str, slot: Slot, i: usize) -> String {
    format!("{name}#{}{i}", slot.letter())
}

#[derive(Debug, PartialEq, Eq)]
struct Manifest {
    slot: Slot,
    parts: usize,
    bytes: usize,
    sha256: String,
}

impl Manifest {
    fn render(&self) -> String {
        format!(
            "{SPLIT_PREFIX}1 slot={} parts={} bytes={} sha256={}",
            self.slot.letter(),
            self.parts,
            self.bytes,
            self.sha256
        )
    }

    fn parse(head: &str) -> Option<Manifest> {
        let mut words = head.strip_prefix(SPLIT_PREFIX)?.split(' ');
        if words.next()? != "1" {
            return None;
        }
        let mut field = |key: &str| words.next()?.strip_prefix(key)?.strip_prefix('=');
        let slot = match field("slot")? {
            "a" => Slot::A,
            "b" => Slot::B,
            _ => return None,
        };
        let parts: usize = field("parts")?.parse().ok()?;
        let bytes: usize = field("bytes")?.parse().ok()?;
        let sha256 = field("sha256")?.to_owned();
        let ok = (1..=MAX_PARTS).contains(&parts)
            && bytes <= MAX_VALUE_LEN
            && sha256.len() == 64
            && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        (ok && words.next().is_none()).then_some(Manifest {
            slot,
            parts,
            bytes,
            sha256,
        })
    }
}

fn hash(value: &str) -> String {
    crate::remote::hash_token(value)
}

/// Why `value` is too long to keep at all, or `None`. Never quotes it.
pub(super) fn too_long(name: &str, value: &str) -> Option<String> {
    (value.len() > MAX_VALUE_LEN).then(|| {
        format!(
            "storing {name} failed: the value is {} bytes, and Pons keeps at most {} KB in the keychain (nothing was stored)",
            value.len(),
            MAX_VALUE_LEN / 1024
        )
    })
}

/// Store `value` as `name`, in one item if it fits, else in parts.
pub(super) fn store(items: &impl Items, name: &str, value: &str) -> Result<(), String> {
    if let Some(why) = too_long(name, value) {
        return Err(why);
    }
    let head = items.fetch_item(name)?;
    if value.len() <= items.item_max(name) && !value.starts_with(SPLIT_PREFIX) {
        items
            .store_item(name, value)
            .map_err(|e| without_value(&e, value))?;
        // The head no longer names any part: what's left is unused, whether
        // the value was split or an earlier split write stopped before its
        // switch (those parts hold a value that was never stored, so they
        // shouldn't wait for a delete). A failure here doesn't undo a value
        // that's stored; the next write or delete tries again.
        let _ = remove_parts(items, name, Slot::A, 1);
        let _ = remove_parts(items, name, Slot::B, 1);
        return Ok(());
    }
    let current = head.as_deref().and_then(Manifest::parse).map(|m| m.slot);
    let slot = current.map_or(Slot::A, Slot::other);
    let parts = cut(value, |i| items.item_max(&part(name, slot, i)));
    let manifest = |parts: usize| Manifest {
        slot,
        parts,
        bytes: value.len(),
        sha256: hash(value),
    };
    let fits = |p: &Vec<&str>| {
        p.len() <= MAX_PARTS && manifest(p.len()).render().len() <= items.item_max(name)
    };
    let Some(parts) = parts.filter(fits) else {
        return Err(format!(
            "storing {name} failed: the keychain's items are too small to hold the value in parts (nothing was stored)"
        ));
    };
    // 1. The new parts, in the slot the head doesn't name (so the value it
    //    names stays whole), upward, then whatever an earlier write that
    //    stopped left above them.
    for (i, p) in parts.iter().enumerate() {
        items
            .store_item(&part(name, slot, i + 1), p)
            .map_err(|e| failed(name, &without_value(&without_value(&e, p), value)))?;
    }
    remove_parts(items, name, slot, parts.len() + 1).map_err(|e| failed(name, &e))?;
    // 2. The switch: one item write.
    // If it fails, it may still have been written (a keychain can fail
    // after writing): the head names the old parts or the new, both whole.
    let rendered = manifest(parts.len()).render();
    items.store_item(name, &rendered).map_err(|e| {
        // The manifest holds the value's hash: keep it out of the error too.
        let e = without_value(&e, &rendered);
        format!("storing {name} in parts failed: it holds its earlier value (if any) or the new one: {e}")
    })?;
    // 3. The old parts (and any an earlier write left). As in the
    //    one-item case, leftovers don't undo a value that's stored.
    let _ = remove_parts(items, name, slot.other(), 1);
    Ok(())
}

fn failed(name: &str, why: &str) -> String {
    format!("storing {name} in parts failed, and its earlier value (if any) is kept: {why}")
}

/// The value stored as `name`, joined from its parts if it has them.
pub(super) fn fetch(items: &impl Items, name: &str) -> Result<Option<String>, String> {
    let Some(head) = items.fetch_item(name)? else {
        return Ok(None);
    };
    if !head.starts_with(SPLIT_PREFIX) {
        return Ok(Some(head));
    }
    let damaged = |why: &str| format!("{name} in the keychain is damaged ({why})");
    let m = Manifest::parse(&head).ok_or_else(|| damaged("its list of parts can't be read"))?;
    let mut value = String::with_capacity(m.bytes);
    for i in 1..=m.parts {
        let p = items
            .fetch_item(&part(name, m.slot, i))?
            .ok_or_else(|| damaged(&format!("part {i} of {} is missing", m.parts)))?;
        value.push_str(&p);
        if value.len() > m.bytes {
            break;
        }
    }
    if value.len() != m.bytes || hash(&value) != m.sha256 {
        return Err(damaged("its parts don't match its list"));
    }
    Ok(Some(value))
}

/// Delete `name` and every part it may have (missing is fine). Parts go
/// first and the head last, so as long as anything is left the head is
/// there and the secret doesn't look deleted.
pub(super) fn delete(items: &impl Items, name: &str) -> Result<(), String> {
    for slot in [Slot::A, Slot::B] {
        remove_parts(items, name, slot, 1)?;
    }
    items.delete_item(name)
}

/// Delete parts `from`, `from + 1`, … of `slot`, top first, so a delete that
/// stops leaves the rest contiguous from `from` for the next one to find.
fn remove_parts(items: &impl Items, name: &str, slot: Slot, from: usize) -> Result<(), String> {
    let mut top = from;
    while top <= MAX_PARTS + 1 && items.fetch_item(&part(name, slot, top))?.is_some() {
        top += 1;
    }
    for i in (from..top).rev() {
        items.delete_item(&part(name, slot, i))?;
    }
    Ok(())
}

/// `value` cut into parts, part `i` (from 1) at most `room(i)` bytes and
/// ending on a character boundary. `None` if an item can't hold a character.
fn cut(value: &str, room: impl Fn(usize) -> usize) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let mut end = room(parts.len() + 1).min(rest.len());
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            return None;
        }
        let (p, tail) = rest.split_at(end);
        parts.push(p);
        rest = tail;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    /// A keychain in memory whose items hold `max` bytes, and which can stop
    /// (every call fails, as if Pons was killed) after `budget` changes.
    #[derive(Default)]
    struct Fake {
        items: RefCell<BTreeMap<String, String>>,
        max: usize,
        budget: Cell<Option<usize>>,
        changes: Cell<usize>,
    }

    impl Fake {
        fn new(max: usize) -> Self {
            Fake {
                max,
                ..Default::default()
            }
        }

        fn spend(&self) -> Result<(), String> {
            if let Some(b) = self.budget.get() {
                if b == 0 {
                    return Err("stopped".into());
                }
                self.budget.set(Some(b - 1));
            }
            self.changes.set(self.changes.get() + 1);
            Ok(())
        }

        fn stopped(&self) -> bool {
            self.budget.get() == Some(0)
        }

        fn accounts(&self) -> Vec<String> {
            self.items.borrow().keys().cloned().collect()
        }
    }

    impl Items for Fake {
        fn item_max(&self, _: &str) -> usize {
            self.max
        }
        fn store_item(&self, account: &str, value: &str) -> Result<(), String> {
            assert!(value.len() <= self.max, "an item over its limit");
            self.spend()?;
            self.items
                .borrow_mut()
                .insert(account.to_owned(), value.to_owned());
            Ok(())
        }
        fn fetch_item(&self, account: &str) -> Result<Option<String>, String> {
            if self.stopped() {
                return Err("stopped".into());
            }
            Ok(self.items.borrow().get(account).cloned())
        }
        fn delete_item(&self, account: &str) -> Result<(), String> {
            self.spend()?;
            self.items.borrow_mut().remove(account);
            Ok(())
        }
    }

    fn value(len: usize, seed: char) -> String {
        // Multi-byte characters so cuts must find boundaries.
        let mut s: String =
            std::iter::repeat_n(format!("{seed}é-SYNTHETIC-"), len / 13 + 1).collect();
        while s.len() > len {
            s.pop();
        }
        s
    }

    #[test]
    fn short_values_stay_one_item_and_long_ones_round_trip() {
        let fake = Fake::new(128);
        store(&fake, "KEY", "short").unwrap();
        assert_eq!(fake.accounts(), ["KEY"]);
        assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some("short"));

        let long = value(8 * 1024, 'x');
        store(&fake, "KEY", &long).unwrap();
        assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some(&*long));
        let head = fake.items.borrow()["KEY"].clone();
        assert!(head.starts_with(SPLIT_PREFIX) && !head.contains("SYNTHETIC"));
        assert!(
            fake.accounts()
                .iter()
                .all(|a| a == "KEY" || a.starts_with("KEY#a"))
        );

        // Replacing uses the other slot and clears the first.
        let longer = value(9 * 1024, 'y');
        store(&fake, "KEY", &longer).unwrap();
        assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some(&*longer));
        assert!(
            fake.accounts()
                .iter()
                .all(|a| a == "KEY" || a.starts_with("KEY#b"))
        );

        // Back to one item: the parts go.
        store(&fake, "KEY", "short again").unwrap();
        assert_eq!(fake.accounts(), ["KEY"]);

        store(&fake, "KEY", &long).unwrap();
        delete(&fake, "KEY").unwrap();
        assert!(fake.accounts().is_empty());
        assert_eq!(fetch(&fake, "KEY").unwrap(), None);
        delete(&fake, "KEY").unwrap();
    }

    #[test]
    fn a_value_that_looks_like_a_manifest_is_split_so_it_reads_back() {
        let fake = Fake::new(128);
        let tricky = format!(
            "{SPLIT_PREFIX}1 slot=a parts=1 bytes=3 sha256={}",
            "0".repeat(64)
        );
        store(&fake, "KEY", &tricky).unwrap();
        assert!(fake.items.borrow()["KEY"] != tricky);
        assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some(&*tricky));
    }

    #[test]
    fn absurd_sizes_are_refused_without_the_value() {
        let fake = Fake::new(2000);
        let huge = value(MAX_VALUE_LEN + 1, 'z');
        let err = store(&fake, "KEY", &huge).unwrap_err();
        assert!(err.contains("64 KB") && !err.contains("SYNTHETIC"), "{err}");
        assert!(fake.accounts().is_empty());
        assert!(store(&fake, "KEY", &value(MAX_VALUE_LEN, 'z')).is_ok());
    }

    /// Stop a write after every possible number of changes: the value read
    /// afterwards is the old one or the new one, whole, never a mix, and
    /// the next write or delete leaves nothing behind.
    #[test]
    fn a_write_that_stops_anywhere_never_reads_as_a_mix() {
        let cases: [(&str, String, String); 5] = [
            ("split over split", value(1000, 'o'), value(1300, 'n')),
            ("split over fewer parts", value(1300, 'o'), value(450, 'n')),
            ("split over one item", "old value".into(), value(700, 'n')),
            ("one item over split", value(700, 'o'), "new value".into()),
            ("split over nothing", String::new(), value(700, 'n')),
        ];
        for (case, old, new) in cases {
            // How many changes the whole write makes.
            let fake = Fake::new(128);
            if !old.is_empty() {
                store(&fake, "KEY", &old).unwrap();
            }
            fake.changes.set(0);
            store(&fake, "KEY", &new).unwrap();
            let total = fake.changes.get();

            for stop in 0..total {
                let fake = Fake::new(128);
                if !old.is_empty() {
                    store(&fake, "KEY", &old).unwrap();
                }
                fake.budget.set(Some(stop));
                let _ = store(&fake, "KEY", &new);
                fake.budget.set(None);
                let read = fetch(&fake, "KEY").unwrap();
                let expect_old = (!old.is_empty()).then(|| old.clone());
                assert!(
                    read == expect_old || read.as_deref() == Some(&*new),
                    "{case}, stopped after {stop} of {total}: read something else"
                );
                // Whatever it left, a later write and a delete clean up.
                store(&fake, "KEY", &new).unwrap();
                assert!(
                    fetch(&fake, "KEY").unwrap().as_deref() == Some(&*new),
                    "{case}"
                );
                delete(&fake, "KEY").unwrap();
                assert!(
                    fake.accounts().is_empty(),
                    "{case}, stop {stop}: {:?}",
                    fake.accounts()
                );
            }
        }
    }

    /// A delete that stops leaves the head (so the secret doesn't look gone)
    /// and the next delete finishes it.
    #[test]
    fn a_delete_that_stops_is_finished_by_the_next() {
        let long = value(1000, 'x');
        let fake = Fake::new(128);
        store(&fake, "KEY", &long).unwrap();
        fake.changes.set(0);
        delete(&fake, "KEY").unwrap();
        let total = fake.changes.get();
        for stop in 0..total {
            let fake = Fake::new(128);
            store(&fake, "KEY", &long).unwrap();
            fake.budget.set(Some(stop));
            assert!(delete(&fake, "KEY").is_err());
            fake.budget.set(None);
            assert!(fake.items.borrow().contains_key("KEY"), "stop {stop}");
            match fetch(&fake, "KEY") {
                Ok(v) => assert!(v.as_deref() == Some(&*long), "stop {stop}"),
                Err(e) => assert!(e.contains("damaged") && !e.contains("SYNTHETIC"), "{e}"),
            }
            delete(&fake, "KEY").unwrap();
            assert!(
                fake.accounts().is_empty(),
                "stop {stop}: {:?}",
                fake.accounts()
            );
        }
    }

    /// Parts of a split write that stopped before its switch hold a value
    /// that was never stored: a later one-item write clears them.
    #[test]
    fn a_short_write_clears_parts_a_stopped_write_left() {
        let fake = Fake::new(128);
        store(&fake, "KEY", "old value").unwrap();
        fake.budget.set(Some(3));
        assert!(store(&fake, "KEY", &value(700, 'n')).is_err());
        fake.budget.set(None);
        assert!(fake.accounts().len() > 1, "the stopped write left parts");
        assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some("old value"));
        store(&fake, "KEY", "new value").unwrap();
        assert_eq!(fake.accounts(), ["KEY"]);
    }

    /// A keychain whose error echoes what it was given (as `security -i`
    /// could) never gets a part, the value or the manifest's hash into
    /// Pons's error.
    #[test]
    fn errors_hold_no_part_value_or_hash() {
        struct Echo(Fake, &'static str);
        impl Items for Echo {
            fn item_max(&self, a: &str) -> usize {
                self.0.item_max(a)
            }
            fn store_item(&self, a: &str, v: &str) -> Result<(), String> {
                let hex: String = v.bytes().map(|b| format!("{b:02x}")).collect();
                if a == self.1 {
                    return Err(format!("refused {v} ({hex})"));
                }
                self.0.store_item(a, v)
            }
            fn fetch_item(&self, a: &str) -> Result<Option<String>, String> {
                self.0.fetch_item(a)
            }
            fn delete_item(&self, a: &str) -> Result<(), String> {
                self.0.delete_item(a)
            }
        }
        let long = value(700, 'x');
        let sha = hash(&long);
        for failing in ["KEY#a3", "KEY"] {
            let echo = Echo(Fake::new(128), failing);
            let err = store(&echo, "KEY", &long).unwrap_err();
            assert!(
                !err.contains("SYNTHETIC") && !err.contains("53594e") && !err.contains(&sha),
                "{failing}: {err}"
            );
        }
    }

    #[test]
    fn changed_or_lost_parts_read_as_damaged_without_the_value() {
        let long = value(1000, 'x');
        for spoil in [
            |items: &mut BTreeMap<String, String>| {
                items.remove("KEY#a3");
            },
            |items: &mut BTreeMap<String, String>| {
                items.insert("KEY#a3".into(), "SYNTHETIC-other".into());
            },
            |items: &mut BTreeMap<String, String>| {
                items.insert("KEY".into(), format!("{SPLIT_PREFIX}garbage"));
            },
        ] {
            let fake = Fake::new(128);
            store(&fake, "KEY", &long).unwrap();
            spoil(&mut fake.items.borrow_mut());
            let err = fetch(&fake, "KEY").unwrap_err();
            assert!(
                err.contains("damaged") && !err.contains("SYNTHETIC"),
                "{err}"
            );
            // A write over a damaged secret still works.
            store(&fake, "KEY", &long).unwrap();
            assert!(fetch(&fake, "KEY").unwrap().as_deref() == Some(&*long));
        }
    }

    #[test]
    fn manifests_parse_strictly() {
        let m = Manifest {
            slot: Slot::B,
            parts: 3,
            bytes: 250,
            sha256: hash("x"),
        };
        assert_eq!(Manifest::parse(&m.render()), Some(m));
        for bad in [
            "pons-split:2 slot=a parts=1 bytes=1 sha256=",
            "pons-split:1 slot=c parts=1 bytes=1",
            "pons-split:1 slot=a parts=0 bytes=1",
            "pons-split:1 slot=a parts=99999 bytes=1",
        ] {
            assert_eq!(Manifest::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn cuts_end_on_character_boundaries() {
        let v = "ééééé";
        let parts = cut(v, |_| 3).unwrap();
        assert_eq!(parts.concat(), v);
        assert!(parts.iter().all(|p| p.len() <= 3));
        assert_eq!(cut("é", |_| 1), None);
    }
}
