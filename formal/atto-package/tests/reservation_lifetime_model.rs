//! Bounded reference model: atomic actions, two clients, two generations, capacity three.
use std::collections::HashSet;
const CAP: u8 = 3;
const MAX_GEN: u8 = 2;
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Phase {
    Idle,
    Copying,
    Pending,
    Cleaned,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Slot {
    generation: u8,
    phase: Phase,
    charge: u8,
    written: u8,
}
const fn idle(generation: u8) -> Slot {
    Slot {
        generation,
        phase: Phase::Idle,
        charge: 0,
        written: 0,
    }
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct State {
    slots: [Slot; 2],
    used: u8,
}
const INITIAL: State = State {
    slots: [idle(0); 2],
    used: 0,
};
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Action {
    Reserve(u8),
    Copy,
    Cancel,
    Finish,
    Cleaned(u8),
    Release(u8),
}

fn valid(s: State) -> bool {
    s.used <= CAP
        && u16::from(s.used) == s.slots.iter().map(|x| u16::from(x.charge)).sum::<u16>()
        && s.slots.iter().all(|x| {
            x.generation <= MAX_GEN
                && x.written <= x.charge
                && match x.phase {
                    Phase::Idle => x.charge == 0 && x.written == 0,
                    Phase::Copying | Phase::Pending => x.generation > 0 && x.charge > 0,
                    Phase::Cleaned => x.generation > 0 && x.charge > 0 && x.written == 0,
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
    s.slots
        .into_iter()
        .enumerate()
        .flat_map(move |(i, x)| {
            let reserve_limit = if x.phase == Phase::Idle && x.generation < MAX_GEN {
                CAP - s.used
            } else {
                0
            };
            let reserve = (1..=reserve_limit).map(move |n| {
                (
                    Action::Reserve(n),
                    Slot {
                        generation: x.generation + 1,
                        phase: Phase::Copying,
                        charge: n,
                        written: 0,
                    },
                    s.used + n,
                )
            });
            let copying = x.phase == Phase::Copying;
            let copy = (copying && x.written < x.charge).then(|| {
                (
                    Action::Copy,
                    Slot {
                        written: x.written + 1,
                        ..x
                    },
                    s.used,
                )
            });
            let pending = Slot {
                phase: Phase::Pending,
                ..x
            };
            let cancel = copying.then_some((Action::Cancel, pending, s.used));
            let finish =
                (copying && x.written == x.charge).then_some((Action::Finish, pending, s.used));
            let callbacks = (0..=MAX_GEN).flat_map(move |g| {
                let cleaned = if x.phase == Phase::Pending && g == x.generation {
                    Slot {
                        phase: Phase::Cleaned,
                        written: 0,
                        ..x
                    }
                } else {
                    x
                };
                let (released, used) = if x.phase == Phase::Cleaned && g == x.generation {
                    (idle(x.generation), s.used - x.charge)
                } else {
                    (x, s.used)
                };
                [
                    (Action::Cleaned(g), cleaned, s.used),
                    (Action::Release(g), released, used),
                ]
            });
            reserve
                .chain(copy)
                .chain(cancel)
                .chain(finish)
                .chain(callbacks)
                .map(move |(a, slot, used)| (i, a, change(s, i, slot, used)))
        })
        .collect()
}
// Independent edge relation: do not call the generator or update helper.
fn contract(s: State, i: usize, a: Action, t: State) -> bool {
    if i >= 2 || !valid(s) || !valid(t) || s.slots[1 - i] != t.slots[1 - i] {
        return false;
    }
    let x = s.slots[i];
    let y = t.slots[i];
    let same_charge = y.generation == x.generation && y.charge == x.charge && s.used == t.used;
    match a {
        Action::Reserve(n) => {
            x.phase == Phase::Idle
                && x.generation < MAX_GEN
                && n > 0
                && n <= CAP - s.used
                && y.generation == x.generation + 1
                && y.phase == Phase::Copying
                && y.charge == n
                && y.written == 0
                && t.used == s.used + n
        }
        Action::Copy => {
            x.phase == Phase::Copying
                && x.written < x.charge
                && same_charge
                && y.phase == Phase::Copying
                && y.written == x.written + 1
        }
        Action::Cancel | Action::Finish => {
            x.phase == Phase::Copying
                && (matches!(a, Action::Cancel) || x.written == x.charge)
                && same_charge
                && y.phase == Phase::Pending
                && y.written == x.written
        }
        Action::Cleaned(g) if x.phase == Phase::Pending && g == x.generation => {
            same_charge && y.phase == Phase::Cleaned && y.written == 0
        }
        Action::Release(g) if x.phase == Phase::Cleaned && g == x.generation => {
            y == idle(x.generation) && t.used == s.used - x.charge
        }
        Action::Cleaned(_) | Action::Release(_) => s == t,
    }
}
// Enumerate the full bounded action alphabet, including invalid reservations.
// Unlike edges(), this does not condition on the source state's phase or charge.
fn action_domain() -> Vec<Action> {
    (0..=CAP + 1)
        .map(Action::Reserve)
        .chain([Action::Copy, Action::Cancel, Action::Finish])
        .chain((0..=MAX_GEN).flat_map(|g| [Action::Cleaned(g), Action::Release(g)]))
        .collect()
}

// Independently enumerate every possible acting slot in the bounded domain.
// The other slot is fixed by the frame condition, and conservation uniquely
// determines used, so no legal target can be omitted by this enumeration.
fn target_domain(s: State, i: usize) -> Vec<State> {
    let phases = [Phase::Idle, Phase::Copying, Phase::Pending, Phase::Cleaned];
    (0..=MAX_GEN)
        .flat_map(|generation| {
            phases.into_iter().flat_map(move |phase| {
                (0..=CAP).flat_map(move |charge| {
                    (0..=CAP).map(move |written| Slot {
                        generation,
                        phase,
                        charge,
                        written,
                    })
                })
            })
        })
        .map(|slot| {
            let slots = if i == 0 {
                [slot, s.slots[1]]
            } else {
                [s.slots[0], slot]
            };
            State {
                slots,
                used: slots[0].charge + slots[1].charge,
            }
        })
        .filter(|&t| valid(t))
        .collect()
}

fn relation_edges(s: State) -> HashSet<(usize, Action, State)> {
    (0..2)
        .flat_map(|i| {
            target_domain(s, i).into_iter().flat_map(move |t| {
                action_domain()
                    .into_iter()
                    .filter(move |&a| contract(s, i, a, t))
                    .map(move |a| (i, a, t))
            })
        })
        .collect()
}

fn relation_complete(s: State, generated: &[(usize, Action, State)]) -> bool {
    let actual: HashSet<_> = generated.iter().copied().collect();
    actual.len() == generated.len() && actual == relation_edges(s)
}

fn checked_edges(s: State) -> Vec<(usize, Action, State)> {
    let generated = edges(s);
    assert!(
        relation_complete(s, &generated),
        "incomplete or duplicated transition relation for {s:?}"
    );
    generated
}

fn witness_mask(s: State, i: usize, a: Action, t: State) -> u8 {
    let x = s.slots[i];
    let lifecycle = match a {
        Action::Release(g) => {
            u8::from(x.phase == Phase::Cleaned && g == x.generation)
                | (u8::from(x.phase == Phase::Pending && g == x.generation) << 1)
                | (u8::from(x.phase == Phase::Cleaned && g > 0 && g < x.generation) << 2)
                | (u8::from(x.phase == Phase::Idle && x.generation > 0 && g == x.generation) << 3)
        }
        Action::Reserve(_) => u8::from(x.generation > 0) << 4,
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
    let transitions: Vec<_> = frontier
        .iter()
        .copied()
        .flat_map(|s| {
            checked_edges(s)
                .into_iter()
                .map(move |(i, a, t)| (s, i, a, t))
        })
        .collect();
    assert!(transitions.iter().all(|&(s, i, a, t)| contract(s, i, a, t)));
    let next: HashSet<_> = transitions
        .iter()
        .map(|&(_, _, _, t)| t)
        .filter(|t| !seen.contains(t))
        .collect();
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
        slots: [
            Slot {
                generation: 2,
                phase: Phase::Pending,
                charge: 2,
                written: 1,
            },
            Slot {
                generation: 1,
                phase: Phase::Copying,
                charge: 1,
                written: 0,
            },
        ],
        used: 3,
    };
    let cleaned = change(
        live,
        0,
        Slot {
            phase: Phase::Cleaned,
            written: 0,
            ..live.slots[0]
        },
        3,
    );
    let released = change(cleaned, 0, idle(2), 1);
    let invalid = [
        (live, Action::Release(2), released),
        (cleaned, Action::Release(1), released),
        (
            released,
            Action::Release(2),
            State {
                used: 0,
                ..released
            },
        ),
        (live, Action::Cleaned(1), cleaned),
        (live, Action::Cleaned(2), released),
        (
            INITIAL,
            Action::Reserve(4),
            change(
                INITIAL,
                0,
                Slot {
                    generation: 1,
                    phase: Phase::Copying,
                    charge: 4,
                    written: 0,
                },
                4,
            ),
        ),
        (
            cleaned,
            Action::Release(2),
            State {
                slots: [idle(2), idle(1)],
                used: 0,
            },
        ),
    ];
    for (s, a, t) in invalid {
        assert!(!contract(s, 0, a, t), "accepted forged {s:?} {a:?} {t:?}");
    }
}

#[test]
fn relation_checker_rejects_omissions_duplicates_and_extra_edges() {
    let generated = edges(INITIAL);
    assert!(relation_complete(INITIAL, &generated));
    // Omit an enabled reservation, not merely an already rejected transition.
    let omitted: Vec<_> = generated
        .iter()
        .copied()
        .filter(|(i, a, _)| !(*i == 0 && *a == Action::Reserve(1)))
        .collect();
    assert_eq!(omitted.len() + 1, generated.len());
    assert!(!relation_complete(INITIAL, &omitted));
    let duplicated: Vec<_> = generated
        .iter()
        .copied()
        .chain(generated.iter().take(1).copied())
        .collect();
    assert!(!relation_complete(INITIAL, &duplicated));
    let extra: Vec<_> = generated
        .iter()
        .copied()
        .chain([(0, Action::Reserve(0), INITIAL)])
        .collect();
    assert!(!relation_complete(INITIAL, &extra));
}

#[test]
fn exhausted_generation_cannot_wrap_or_reserve_again() {
    let exhausted = State {
        slots: [idle(MAX_GEN), idle(0)],
        used: 0,
    };
    let generated = checked_edges(exhausted);
    assert!(
        !generated
            .iter()
            .any(|(i, a, _)| *i == 0 && matches!(a, Action::Reserve(_)))
    );
    assert!(
        generated
            .iter()
            .any(|(i, a, _)| *i == 1 && *a == Action::Reserve(CAP))
    );
    let wrapped = State {
        slots: [
            Slot {
                generation: 1,
                phase: Phase::Copying,
                charge: 1,
                written: 0,
            },
            idle(0),
        ],
        used: 1,
    };
    assert!(valid(wrapped));
    assert!(!contract(exhausted, 0, Action::Reserve(1), wrapped));
}
