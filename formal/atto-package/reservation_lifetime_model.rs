//! Bounded reference model: atomic actions, two clients, two generations, capacity three.
use std::collections::{HashSet, VecDeque};
const CAP: u8 = 3;
const MAX_GEN: u8 = 2;
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Phase { Idle, Copying, Pending, Cleaned }
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Slot { gen: u8, phase: Phase, charge: u8, written: u8 }
const fn idle(gen: u8) -> Slot {
    Slot { gen, phase: Phase::Idle, charge: 0, written: 0 }
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct State { slots: [Slot; 2], used: u8 }
const INITIAL: State = State { slots: [idle(0); 2], used: 0 };
#[derive(Clone, Copy, Debug)]
enum Action { Reserve(u8), Copy, Cancel, Finish, Cleaned(u8), Release(u8) }

fn valid(s: State) -> bool {
    s.used <= CAP
        && u16::from(s.used) == s.slots.iter().map(|x| u16::from(x.charge)).sum::<u16>()
        && s.slots.iter().all(|x| {
            x.gen <= MAX_GEN && x.written <= x.charge
                && match x.phase {
                    Phase::Idle => x.charge == 0 && x.written == 0,
                    Phase::Copying | Phase::Pending => x.gen > 0 && x.charge > 0,
                    Phase::Cleaned => x.gen > 0 && x.charge > 0 && x.written == 0,
                }
        })
}
fn change(s: State, i: usize, slot: Slot, used: u8) -> State {
    let mut slots = s.slots;
    slots[i] = slot;
    State { slots, used }
}
fn edges(s: State) -> Vec<(usize, Action, State)> {
    let mut out = Vec::new();
    for (i, x) in s.slots.into_iter().enumerate() {
        let mut add = |a, slot, used| out.push((i, a, change(s, i, slot, used)));
        if x.phase == Phase::Idle && x.gen < MAX_GEN {
            for n in 1..=CAP - s.used {
                add(Action::Reserve(n), Slot { gen: x.gen + 1, phase: Phase::Copying, charge: n, written: 0 }, s.used + n);
            }
        }
        if x.phase == Phase::Copying {
            if x.written < x.charge {
                add(Action::Copy, Slot { written: x.written + 1, ..x }, s.used);
            }
            let pending = Slot { phase: Phase::Pending, ..x };
            add(Action::Cancel, pending, s.used);
            if x.written == x.charge { add(Action::Finish, pending, s.used); }
        }
        for g in 0..=MAX_GEN {
            let cleaned = if x.phase == Phase::Pending && g == x.gen {
                Slot { phase: Phase::Cleaned, written: 0, ..x }
            } else { x };
            add(Action::Cleaned(g), cleaned, s.used);
            let (released, used) = if x.phase == Phase::Cleaned && g == x.gen {
                (idle(x.gen), s.used - x.charge)
            } else { (x, s.used) };
            add(Action::Release(g), released, used);
        }
    }
    out
}
// Independent edge relation: do not call the generator or update helper.
fn contract(s: State, i: usize, a: Action, t: State) -> bool {
    if i >= 2 || !valid(s) || !valid(t) || s.slots[1 - i] != t.slots[1 - i] { return false; }
    let x = s.slots[i];
    let y = t.slots[i];
    let same_charge = y.gen == x.gen && y.charge == x.charge && s.used == t.used;
    match a {
        Action::Reserve(n) => x.phase == Phase::Idle && x.gen < MAX_GEN
            && n > 0 && n <= CAP - s.used && y.gen == x.gen + 1
            && y.phase == Phase::Copying && y.charge == n && y.written == 0 && t.used == s.used + n,
        Action::Copy => x.phase == Phase::Copying && x.written < x.charge
            && same_charge && y.phase == Phase::Copying && y.written == x.written + 1,
        Action::Cancel | Action::Finish => x.phase == Phase::Copying
            && (matches!(a, Action::Cancel) || x.written == x.charge)
            && same_charge && y.phase == Phase::Pending && y.written == x.written,
        Action::Cleaned(g) if x.phase == Phase::Pending && g == x.gen =>
            same_charge && y.phase == Phase::Cleaned && y.written == 0,
        Action::Release(g) if x.phase == Phase::Cleaned && g == x.gen =>
            y == idle(x.gen) && t.used == s.used - x.charge,
        Action::Cleaned(_) | Action::Release(_) => s == t,
    }
}
#[test]
fn exhaustive_reservation_lifetime() {
    let mut seen = HashSet::from([INITIAL]);
    let mut queue = VecDeque::from([(INITIAL, 0usize)]);
    let mut count = 0;
    let mut depth = 0;
    let mut witnesses = [false; 7];
    while let Some((s, d)) = queue.pop_front() {
        assert!(valid(s));
        depth = depth.max(d);
        for (i, a, t) in edges(s) {
            assert!(contract(s, i, a, t), "{s:?} {i} {a:?} {t:?}");
            count += 1;
            let x = s.slots[i];
            match a {
                Action::Release(g) if x.phase == Phase::Cleaned && g == x.gen => witnesses[0] = true,
                Action::Release(g) if x.phase == Phase::Pending && g == x.gen => witnesses[1] = true,
                Action::Release(g) if x.phase == Phase::Cleaned && g > 0 && g < x.gen => witnesses[2] = true,
                Action::Release(g) if x.phase == Phase::Idle && x.gen > 0 && g == x.gen => witnesses[3] = true,
                Action::Reserve(_) if x.gen > 0 => witnesses[4] = true,
                Action::Cancel if x.written > 0 && x.written < x.charge => witnesses[5] = true,
                _ => {}
            }
            if t.used == CAP && t.slots.iter().all(|z| z.charge > 0) { witnesses[6] = true; }
            if seen.insert(t) { queue.push_back((t, d + 1)); }
        }
    }
    assert_eq!((seen.len(), count, depth), (641, 8704, 17));
    assert_eq!(witnesses, [true; 7]);
    println!("reservation lifetime: {} states, {count} transitions, depth {depth}; 7 witnesses", seen.len());
}
#[test]
fn rejects_forged_lifetime_edges() {
    let live = State {
        slots: [Slot { gen: 2, phase: Phase::Pending, charge: 2, written: 1 },
                Slot { gen: 1, phase: Phase::Copying, charge: 1, written: 0 }],
        used: 3,
    };
    let cleaned = change(live, 0, Slot { phase: Phase::Cleaned, written: 0, ..live.slots[0] }, 3);
    let released = change(cleaned, 0, idle(2), 1);
    let invalid = [
        (live, Action::Release(2), released),
        (cleaned, Action::Release(1), released),
        (released, Action::Release(2), State { used: 0, ..released }),
        (live, Action::Cleaned(1), cleaned),
        (live, Action::Cleaned(2), released),
        (INITIAL, Action::Reserve(4), change(INITIAL, 0, Slot { gen: 1, phase: Phase::Copying, charge: 4, written: 0 }, 4)),
        (cleaned, Action::Release(2), State { slots: [idle(2), idle(1)], used: 0 }),
    ];
    for (s, a, t) in invalid {
        assert!(!contract(s, 0, a, t), "accepted forged {s:?} {a:?} {t:?}");
    }
    println!("reservation lifetime: 7 forged transitions rejected");
}
