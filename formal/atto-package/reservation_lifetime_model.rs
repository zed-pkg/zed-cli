//! Bounded reference model: atomic actions, two clients, two generations, capacity three.
use std::collections::HashSet;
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
    State {
        slots: std::array::from_fn(|j| if j == i { slot } else { s.slots[j] }),
        used,
    }
}
fn edges(s: State) -> Vec<(usize, Action, State)> {
    s.slots.into_iter().enumerate().flat_map(move |(i, x)| {
        let reserve_limit = if x.phase == Phase::Idle && x.gen < MAX_GEN {
            CAP - s.used
        } else {
            0
        };
        let reserve = (1..=reserve_limit).map(move |n| {
            (Action::Reserve(n), Slot {
                gen: x.gen + 1, phase: Phase::Copying, charge: n, written: 0,
            }, s.used + n)
        });
        let copying = x.phase == Phase::Copying;
        let copy = (copying && x.written < x.charge).then(|| {
            (Action::Copy, Slot { written: x.written + 1, ..x }, s.used)
        });
        let pending = Slot { phase: Phase::Pending, ..x };
        let cancel = copying.then_some((Action::Cancel, pending, s.used));
        let finish = (copying && x.written == x.charge)
            .then_some((Action::Finish, pending, s.used));
        let callbacks = (0..=MAX_GEN).flat_map(move |g| {
            let cleaned = if x.phase == Phase::Pending && g == x.gen {
                Slot { phase: Phase::Cleaned, written: 0, ..x }
            } else {
                x
            };
            let (released, used) = if x.phase == Phase::Cleaned && g == x.gen {
                (idle(x.gen), s.used - x.charge)
            } else {
                (x, s.used)
            };
            [
                (Action::Cleaned(g), cleaned, s.used),
                (Action::Release(g), released, used),
            ]
        });
        reserve.chain(copy).chain(cancel).chain(finish).chain(callbacks)
            .map(move |(a, slot, used)| (i, a, change(s, i, slot, used)))
    }).collect()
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
fn witness_mask(s: State, i: usize, a: Action, t: State) -> u8 {
    let x = s.slots[i];
    let lifecycle = match a {
        Action::Release(g) => {
            u8::from(x.phase == Phase::Cleaned && g == x.gen)
                | (u8::from(x.phase == Phase::Pending && g == x.gen) << 1)
                | (u8::from(x.phase == Phase::Cleaned && g > 0 && g < x.gen) << 2)
                | (u8::from(x.phase == Phase::Idle && x.gen > 0 && g == x.gen) << 3)
        }
        Action::Reserve(_) => u8::from(x.gen > 0) << 4,
        Action::Cancel => u8::from(x.written > 0 && x.written < x.charge) << 5,
        Action::Copy | Action::Finish | Action::Cleaned(_) => 0,
    };
    lifecycle | (u8::from(t.used == CAP && t.slots.iter().all(|z| z.charge > 0)) << 6)
}

// Breadth-first layers preserve shortest-path depths. Each layer owns its
// frontier and accumulated facts; recursion is bounded by this finite model.
fn explore(
    frontier: HashSet<State>,
    seen: HashSet<State>,
    count: usize,
    depth: usize,
    witnesses: u8,
) -> (usize, usize, usize, u8) {
    assert!(frontier.iter().copied().all(valid));
    let transitions: Vec<_> = frontier.iter().copied().flat_map(|s| {
        edges(s).into_iter().map(move |(i, a, t)| (s, i, a, t))
    }).collect();
    assert!(transitions.iter().all(|&(s, i, a, t)| contract(s, i, a, t)));
    let next: HashSet<_> = transitions.iter().map(|&(_, _, _, t)| t)
        .filter(|t| !seen.contains(t)).collect();
    let count = count + transitions.len();
    let witnesses = transitions.iter().fold(witnesses, |mask, &(s, i, a, t)| {
        mask | witness_mask(s, i, a, t)
    });
    if next.is_empty() {
        return (seen.len(), count, depth, witnesses);
    }
    let visited = seen.union(&next).copied().collect();
    explore(next, visited, count, depth + 1, witnesses)
}

#[test]
fn exhaustive_reservation_lifetime() {
    assert_eq!(
        explore(HashSet::from([INITIAL]), HashSet::from([INITIAL]), 0, 0, 0),
        (641, 8704, 17, 0b111_1111),
    );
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
}
