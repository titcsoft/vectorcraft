//! Places in a list as text that sorts: a new item gets a place between its neighbours', so
//! adding or moving one item writes one entry. Items two replicas put in one spot at once can get
//! the same place; they then stand in the order of their keys.

/// Where the first item of an empty list goes, with room before it.
const FIRST: u32 = 0x1000_0000;

fn digit(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => 15,
    }
}

fn after(a: Option<&str>) -> String {
    let n = match a {
        None => FIRST,
        Some(a) => a.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or(u32::MAX - 1).saturating_add(1),
    };
    let next = format!("{n:08x}");
    if a.is_some_and(|a| next.as_str() <= a) { format!("{}8", a.unwrap_or_default()) } else { next }
}

/// A place after `a` and before `b`, where `a < b`.
pub(crate) fn between(a: Option<&str>, b: Option<&str>) -> String {
    let Some(b) = b else { return after(a) };
    let (a, b) = (a.unwrap_or_default().as_bytes(), b.as_bytes());
    let mut out = String::new();
    let mut bounded = true;
    for i in 0.. {
        let low = a.get(i).map_or(0, |c| digit(*c));
        let high = if bounded { b.get(i).map_or(0, |c| digit(*c)) } else { 16 };
        if high > low + 1 {
            out.push(char::from_digit(u32::from((low + high) / 2), 16).unwrap_or('8'));
            break;
        }
        out.push(char::from_digit(u32::from(low), 16).unwrap_or('0'));
        if high > low {
            bounded = false;
        } else if i > a.len() && i > b.len() {
            break;
        }
    }
    out
}

/// The items of `list` that need a new place, with it, so that sorting by place and then key gives
/// `list`. `place` is each item's place now. The most items keep theirs.
pub(crate) fn assign<'a, K: Ord>(list: &[K], place: impl Fn(&K) -> Option<&'a str>) -> Vec<(usize, String)> {
    let now: Vec<Option<&str>> = list.iter().map(&place).collect();
    let mut keep = vec![false; list.len()];
    for i in longest_rising(list, &now) {
        if let Some(k) = keep.get_mut(i) {
            *k = true;
        }
    }
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut last: Option<String> = None;
    let mut next_kept = 0;
    for i in 0..list.len() {
        if keep.get(i) == Some(&true) {
            last = now.get(i).copied().flatten().map(str::to_string);
            continue;
        }
        next_kept = next_kept.max(i + 1);
        // The next item that keeps its place, passing over (and moving) those that share `last`'s:
        // nothing fits between two equal places.
        let next = loop {
            match keep.get(next_kept) {
                None => break None,
                Some(false) => next_kept += 1,
                Some(true) => {
                    let at = now.get(next_kept).copied().flatten();
                    if at > last.as_deref() {
                        break at;
                    }
                    if let Some(k) = keep.get_mut(next_kept) {
                        *k = false;
                    }
                }
            }
        };
        let to = between(last.as_deref(), next);
        last = Some(to.clone());
        out.push((i, to));
    }
    out
}

/// The indexes of a longest run of items, not necessarily adjacent, whose (place, key) rises.
fn longest_rising<K: Ord>(list: &[K], now: &[Option<&str>]) -> Vec<usize> {
    let at = |i: usize| now.get(i).copied().flatten().zip(list.get(i));
    // `tails[n]`: the item ending the rising run of length n + 1 whose end is lowest.
    let mut tails: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = vec![None; list.len()];
    for i in 0..list.len() {
        let Some(this) = at(i) else { continue };
        let n = tails.partition_point(|t| at(*t).is_some_and(|x| x < this));
        if let Some(b) = before.get_mut(i) {
            *b = n.checked_sub(1).and_then(|p| tails.get(p).copied());
        }
        match tails.get_mut(n) {
            Some(t) => *t = i,
            None => tails.push(i),
        }
    }
    let mut run = Vec::with_capacity(tails.len());
    let mut i = tails.last().copied();
    while let Some(x) = i {
        run.push(x);
        i = before.get(x).copied().flatten();
    }
    run.reverse();
    run
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_place_between_two_sorts_between_them() {
        let mut places = vec![between(None, None)];
        let mut x = 7usize;
        for _ in 0..2000 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let i = (x >> 33) % (places.len() + 1);
            let a = i.checked_sub(1).map(|p| places[p].as_str());
            let b = places.get(i).map(String::as_str);
            let new = between(a, b);
            assert!(a.is_none_or(|a| a < new.as_str()) && b.is_none_or(|b| new.as_str() < b), "{a:?} {new} {b:?}");
            places.insert(i, new);
        }
    }

    #[test]
    fn assigned_places_give_the_list_back_and_a_move_writes_one() {
        let mut held: BTreeMap<u32, String> = BTreeMap::new();
        let mut settle = |list: &[u32]| {
            let changed = assign(list, |k| held.get(k).map(String::as_str));
            for (i, p) in &changed {
                held.insert(list[*i], p.clone());
            }
            let mut back: Vec<u32> = list.to_vec();
            back.sort_by_key(|k| (held[k].clone(), *k));
            assert_eq!(back, list);
            changed.len()
        };
        assert_eq!(settle(&[5, 1, 9, 3]), 4);
        assert_eq!(settle(&[5, 9, 3, 1]), 1);
        assert_eq!(settle(&[3, 5, 9, 1]), 1);
        assert_eq!(settle(&[3, 5, 7, 9, 1, 2]), 2);
    }

    #[test]
    fn items_that_share_a_place_are_told_apart_when_something_goes_between() {
        let held = BTreeMap::from([(1, "10000000"), (2, "10000000"), (3, "10000001")]);
        let list = [1, 9, 2, 3];
        let mut now: BTreeMap<u32, String> = held.iter().map(|(k, v)| (*k, v.to_string())).collect();
        for (i, p) in assign(&list, |k| held.get(k).copied()) {
            now.insert(list[i], p);
        }
        let mut back = list;
        back.sort_by_key(|k| (now[k].clone(), *k));
        assert_eq!(back, list);
    }
}
