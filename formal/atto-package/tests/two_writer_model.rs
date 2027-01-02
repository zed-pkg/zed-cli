//! Exhaustive finite abstraction: two writers, one immutable slot, one lock.
//! No filesystem, compiler, liveness, or arbitrary-writer proof is claimed.
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Stage {
    Empty,
    Matching,
    Tampered,
    Verified,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct State {
    stage: [Stage; 2],
    store: bool,
    link: bool,
    mismatch: bool,
    crash: bool,
    race: bool,
    installed: bool,
}

const INITIAL: State = State {
    stage: [Stage::Empty; 2],
    store: false,
    link: false,
    mismatch: false,
    crash: false,
    race: false,
    installed: false,
};

#[derive(Clone, Copy, Debug)]
enum Action {
    DownloadMatching(usize),
    DownloadTampered(usize),
    Verify(usize),
    Reject(usize),
    Promote(usize),
    LoseRace(usize),
    Crash(usize),
    Install,
}

fn staged(s: State, writer: usize, stage: Stage) -> State {
    let mut next = s;
    next.stage[writer] = stage;
    next
}

fn successors(s: State) -> Vec<(Action, State)> {
    let mut out = Vec::new();
    for (writer, stage) in s.stage.into_iter().enumerate() {
        match stage {
            Stage::Empty => {
                out.push((
                    Action::DownloadMatching(writer),
                    staged(s, writer, Stage::Matching),
                ));
                out.push((
                    Action::DownloadTampered(writer),
                    staged(s, writer, Stage::Tampered),
                ));
            }
            Stage::Matching => {
                out.push((Action::Verify(writer), staged(s, writer, Stage::Verified)))
            }
            Stage::Tampered => out.push((
                Action::Reject(writer),
                State {
                    mismatch: true,
                    ..staged(s, writer, Stage::Empty)
                },
            )),
            Stage::Verified if s.store => out.push((
                Action::LoseRace(writer),
                State {
                    race: true,
                    ..staged(s, writer, Stage::Empty)
                },
            )),
            Stage::Verified => out.push((
                Action::Promote(writer),
                State {
                    store: true,
                    ..staged(s, writer, Stage::Empty)
                },
            )),
        }
        if stage != Stage::Empty {
            out.push((
                Action::Crash(writer),
                State {
                    crash: true,
                    ..staged(s, writer, Stage::Empty)
                },
            ));
        }
    }
    if s.store && !s.link {
        out.push((
            Action::Install,
            State {
                link: true,
                installed: true,
                ..s
            },
        ));
    }
    out
}

fn valid(s: State) -> bool {
    (!s.link || s.store) && s.installed == s.link
}

// Independent action contract: specify the expected pre/post state without
// calling the transition generator or its staging helper.
fn valid_edge(before: State, action: Action, after: State) -> bool {
    if !valid(before)
        || !valid(after)
        || (before.store && !after.store)
        || (before.link && !after.link)
    {
        return false;
    }
    let mut expected = before;
    let (writer, required, target) = match action {
        Action::DownloadMatching(w) => (w, Stage::Empty, Stage::Matching),
        Action::DownloadTampered(w) => (w, Stage::Empty, Stage::Tampered),
        Action::Verify(w) => (w, Stage::Matching, Stage::Verified),
        Action::Reject(w) => {
            expected.mismatch = true;
            (w, Stage::Tampered, Stage::Empty)
        }
        Action::Promote(w) if !before.store => {
            expected.store = true;
            (w, Stage::Verified, Stage::Empty)
        }
        Action::LoseRace(w) if before.store => {
            expected.race = true;
            (w, Stage::Verified, Stage::Empty)
        }
        Action::Crash(w) => {
            expected.crash = true;
            let Some(&required) = before.stage.get(w) else {
                return false;
            };
            if required == Stage::Empty {
                return false;
            }
            (w, required, Stage::Empty)
        }
        Action::Install if before.store && !before.link => {
            expected.link = true;
            expected.installed = true;
            return expected == after;
        }
        _ => return false,
    };
    if before.stage.get(writer) != Some(&required) {
        return false;
    }
    expected.stage[writer] = target;
    expected == after
}

fn explore(bound: Option<usize>) -> (usize, usize, usize) {
    let mut seen = HashSet::from([INITIAL]);
    let mut queue = VecDeque::from([(INITIAL, 0)]);
    let mut edges = 0;
    let mut max_depth = 0;
    while let Some((state, depth)) = queue.pop_front() {
        assert!(valid(state), "invalid reachable state: {state:?}");
        max_depth = max_depth.max(depth);
        if bound == Some(depth) {
            continue;
        }
        for (action, next) in successors(state) {
            assert!(
                valid_edge(state, action, next),
                "unsafe edge: {state:?} {action:?} {next:?}"
            );
            edges += 1;
            if seen.insert(next) {
                queue.push_back((next, depth + 1));
            }
        }
    }
    assert!(seen.iter().any(|s| s.mismatch));
    assert!(seen.iter().any(|s| s.crash));
    assert!(seen.iter().any(|s| s.race));
    assert!(seen.iter().any(|s| s.installed));
    (seen.len(), edges, max_depth)
}

#[test]
fn historical_bound_matches_reference() {
    assert_eq!(explore(Some(12)), (302, 1239, 12));
}

#[test]
fn exhaustive_closure_and_all_edges() {
    assert_eq!(explore(None), (320, 1408, 15));
}

#[test]
fn independent_contract_rejects_forged_edges() {
    let tampered = State {
        stage: [Stage::Tampered, Stage::Matching],
        ..INITIAL
    };
    let verified = State {
        stage: [Stage::Verified, Stage::Matching],
        store: true,
        ..INITIAL
    };
    assert!(!valid_edge(
        INITIAL,
        Action::Promote(0),
        State {
            store: true,
            ..INITIAL
        }
    ));
    assert!(!valid_edge(
        INITIAL,
        Action::Install,
        State {
            link: true,
            installed: true,
            ..INITIAL
        }
    ));
    assert!(!valid_edge(
        tampered,
        Action::Verify(0),
        State {
            stage: [Stage::Verified, Stage::Matching],
            ..tampered
        }
    ));
    assert!(!valid_edge(
        verified,
        Action::LoseRace(0),
        State {
            race: true,
            ..INITIAL
        }
    ));
    assert!(!valid_edge(
        tampered,
        Action::Crash(0),
        State {
            crash: true,
            ..INITIAL
        }
    ));
}

#[cfg(test)]
mod reservation_lifetime_model;
