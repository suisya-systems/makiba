//! Issue 2930: the look at the run's processes (`base::process::settled_resting`) outlasts a burst
//! of processes that start and end beside it, and tells no process that ended long before. What it
//! cannot tell stays an error.
//!
//! The lists, the pids and the answers are given here, so that the test needs no process and no
//! clock and is judged on every system.

use makiba::base::process::Stage::{Ended, Runs};
use makiba::base::process::{Processes, Stage, settled_resting};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io;
use std::time::Duration;

/// A pid, the second its process began, and how far that is.
type Row = (u32, i64, Stage);

/// One round: the list before, the pids of the moment, and the list after.
struct Round<'a> {
    before: &'a [Row],
    moment: &'a [u32],
    after: &'a [Row],
}

fn processes(rows: &[Row]) -> Processes {
    rows.iter()
        .map(|(pid, began, stage)| ((*pid, (*began, 0)), *stage))
        .collect()
}

/// The look over `rounds`, in which each list after is the next one's list before; it must end with
/// the last of them, without a rest. `yes` says which pids are answered yes at which question. What
/// it tells, and the pids it asked about.
fn look(rounds: &[Round], yes: impl Fn(u32, usize) -> bool) -> (Vec<u32>, Vec<u32>) {
    for pair in rounds.windows(2) {
        assert_eq!(pair[0].after, pair[1].before, "the rounds do not join");
    }
    let mut lists = std::iter::once(rounds[0].before)
        .chain(rounds.iter().map(|r| r.after))
        .map(processes);
    let mut moments = rounds.iter().map(|r| r.moment.iter().copied().collect());
    let mut asked = Vec::new();
    let told = settled_resting(
        || Ok(lists.next().expect("one list too many")),
        || Ok(moments.next().expect("one round too many")),
        |pid| {
            asked.push(pid);
            Ok(yes(pid, asked.len()))
        },
        |time| panic!("rested {time:?}"),
    );
    assert!(lists.next().is_none(), "one round too few");
    (told.unwrap(), asked)
}

/// The system answers of a pid that is gone as it does of a process of the run. So a yes about 7,
/// which ended while it was asked, is not told; 8, which it started, is asked, and is told.
#[test]
fn a_yes_about_a_process_that_ended_while_it_was_asked_is_not_told() {
    let first = [(1, 1, Runs), (7, 1, Runs)];
    let then = [(1, 1, Runs), (8, 2, Runs)];
    let rounds = [
        Round {
            before: &first,
            moment: &[1, 7],
            after: &then,
        },
        Round {
            before: &then,
            moment: &[1, 8],
            after: &then,
        },
    ];
    let (told, asked) = look(&rounds, |pid, _| pid == 7);
    assert!(told.is_empty(), "{told:?}");
    assert_eq!(asked, [1, 7, 8]);
    let (told, _) = look(&rounds, |pid, _| pid == 7 || pid == 8);
    assert_eq!(told, [8]);
}

/// Nor is one about 7, which ran when it was asked, once it has ended before the round that
/// settles: it is gone then, has ended and was not waited for, or its pid is another process's,
/// which is asked itself. The start of 9 spoils the first round.
#[test]
fn a_yes_about_a_process_that_ended_in_an_earlier_round_is_not_told() {
    let first = [(1, 1, Runs), (7, 1, Runs)];
    let then = [(1, 1, Runs), (7, 1, Runs), (9, 2, Runs)];
    let ends: [(&[Row], &[u32], &[u32]); 3] = [
        (&[(1, 1, Runs), (9, 2, Runs)], &[1, 9], &[1, 7, 9]),
        (
            &[(1, 1, Runs), (7, 1, Ended), (9, 2, Runs)],
            &[1, 7, 9],
            &[1, 7, 9],
        ),
        (
            &[(1, 1, Runs), (7, 3, Runs), (9, 2, Runs)],
            &[1, 7, 9],
            &[1, 7, 9, 7],
        ),
    ];
    for (last, pids, all_asked) in ends {
        let rounds = [
            Round {
                before: &first,
                moment: &[1, 7, 9],
                after: &then,
            },
            Round {
                before: &then,
                // One that starts and ends beside it spoils this round too.
                moment: &[1, 7, 9, 10],
                after: last,
            },
            Round {
                before: last,
                moment: pids,
                after: last,
            },
        ];
        // The second question is the one about the first holder of the pid 7.
        let (told, asked) = look(&rounds, |_, nth| nth == 2);
        assert!(told.is_empty(), "{last:?}: {told:?}");
        assert_eq!(asked, all_asked, "{last:?}");
    }
}

/// A process that was there at the moment and has ended by the list after it may have started
/// another between the two, which no list shows: its yes is told. So is that of one that still
/// runs, asked rounds before.
#[test]
fn a_yes_about_a_process_that_was_there_at_the_last_moment_is_told() {
    let first = [(1, 1, Runs), (7, 1, Runs)];
    let ended = [(1, 1, Runs), (7, 1, Ended), (8, 2, Runs)];
    for last in [&ended[..], &first[..]] {
        let rounds = [
            Round {
                before: &first,
                moment: &[1, 7, 9],
                after: &first,
            },
            Round {
                before: &first,
                moment: &[1, 7],
                after: last,
            },
        ];
        let (told, asked) = look(&rounds, |pid, _| pid == 7);
        assert_eq!(told, [7], "{last:?}");
        assert_eq!(asked, [1, 7], "{last:?}");
    }
}

/// What a look over 1, which runs throughout, did when its first `spoilt` rounds were spoilt by the
/// pid 9, which is in no list.
struct Spoilt {
    told: io::Result<Vec<u32>>,
    /// The lists read, the pids read and the rests, in order.
    steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    List,
    Pids,
    Rest(u64),
}

fn spoilt(spoilt: usize) -> Spoilt {
    let steps = RefCell::new(Vec::new());
    let rounds = Cell::new(0);
    let told = settled_resting(
        || {
            steps.borrow_mut().push(Step::List);
            Ok(processes(&[(1, 1, Runs)]))
        },
        || {
            steps.borrow_mut().push(Step::Pids);
            rounds.set(rounds.get() + 1);
            let more = (rounds.get() <= spoilt).then_some(9);
            Ok(BTreeSet::from_iter([1].into_iter().chain(more)))
        },
        |_| Ok(false),
        |time: Duration| {
            let ms = u64::try_from(time.as_millis()).unwrap();
            assert_eq!(time, Duration::from_millis(ms));
            steps.borrow_mut().push(Step::Rest(ms));
        },
    );
    Spoilt {
        told,
        steps: steps.into_inner(),
    }
}

/// The steps of a look of `rounds` rounds, with the rests it must make.
fn steps_of(rounds: usize) -> Vec<Step> {
    let rests = [1, 2, 4, 8, 16].into_iter().chain(std::iter::repeat(32));
    let rests = std::iter::repeat_n(None, 4).chain(rests.map(Some));
    let mut steps = vec![Step::List];
    for rest in rests.take(rounds) {
        if let Some(ms) = rest {
            steps.extend([Step::Rest(ms), Step::List]);
        }
        steps.extend([Step::Pids, Step::List]);
    }
    steps
}

/// A look that settles in its first four rounds never rests. A later round comes after a rest, each
/// longer than the one before up to 32 ms, and on a list read after it.
#[test]
fn a_look_rests_before_each_round_after_the_fourth() {
    for bad in 0..20 {
        let look = spoilt(bad);
        assert_eq!(look.told.unwrap(), Vec::<u32>::new(), "{bad}");
        assert_eq!(look.steps, steps_of(bad + 1), "{bad}");
    }
    assert!(
        !steps_of(4).iter().any(|s| matches!(s, Step::Rest(_))),
        "no rest in the first four"
    );
}

/// After twenty rounds what was not told is an error, however long the look rested.
#[test]
fn a_look_that_never_settles_is_an_error() {
    let look = spoilt(usize::MAX);
    assert!(look.told.is_err(), "{:?}", look.told);
    assert_eq!(look.steps, steps_of(20));
    let rested: u64 = look
        .steps
        .iter()
        .map(|s| if let Step::Rest(ms) = s { *ms } else { 0 })
        .sum();
    assert_eq!(rested, 383);
}
