//! Issue 2962: the kept list of followed pull requests, and the one kept with the scouts, are what
//! a read made now would say: after each kind of change, whoever wrote it, and as a day ends with
//! nothing written.

use super::*;

struct Ledger {
    /// The handle that keeps.
    w: StateWriter,
    other: StateWriter,
    _dir: tempfile::TempDir,
}

impl Ledger {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let w = StateWriter::open(&path).unwrap();
        w.conn()
            .execute(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p')",
                [],
            )
            .unwrap();
        let other = StateWriter::open(&path).unwrap();
        Ledger {
            w,
            other,
            _dir: dir,
        }
    }

    /// Run `n` with `o/p#n` registered at head `h`, its CI failed there.
    fn registered(&self, n: i64) {
        let c = self.w.conn();
        c.execute(
            "INSERT INTO runs (id, task_id, project_id, pattern, title, status)
             VALUES (?1, 't' || ?1, 1, 'B', 't', 'in_use')",
            [n],
        )
        .unwrap();
        event(&self.w, n, "pr_opened", json!({"head_oid": "h"}));
        event(
            &self.w,
            n,
            "ci_completed",
            json!({"head_oid": "h", "status": "failed"}),
        );
        c.execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion, finished_at)
             VALUES ('o/p', ?1, 'h', ?1, 'completed', 'failed', '2026-01-05T00:00:00.000Z')",
            [n],
        )
        .unwrap();
    }

    /// What is kept at the time `now`: the followed, and the pull requests scouted. Held equal to
    /// what a read made then says.
    fn kept(&self, now: i64) -> (Vec<Followed>, Vec<i64>) {
        self.w.set_now_ms(now);
        let c = self.w.conn();
        let follows = followed_at(c, Now::At(now)).unwrap();
        let scouted = scout_candidates_of(c, &follows, Now::At(now)).unwrap();
        assert_eq!(followed_kept(&self.w).unwrap(), follows, "at {now}");
        let both = scouted_kept(&self.w).unwrap();
        assert_eq!(both, (follows, scouted), "at {now}");
        (both.0, both.1.into_iter().map(|c| c.pr).collect())
    }

    /// Run `n` ended without a result it is watched again for, long ago.
    fn unread(&self, n: i64) {
        self.registered(n);
        event(
            &self.w,
            n,
            "ci_watch_failed",
            json!({"head_oid": "h", "reason": "poller_crashed"}),
        );
        self.w
            .conn()
            .execute(
                "UPDATE pr_watches SET status = 'failed', conclusion = NULL WHERE pr = ?1",
                [n],
            )
            .unwrap();
    }

    fn watched(&self, n: i64) -> bool {
        self.w
            .conn()
            .query_row(
                "SELECT status = 'watching' FROM pr_watches WHERE pr = ?1",
                [n],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn event(w: &StateWriter, n: i64, kind: &str, more: Value) -> i64 {
    let mut payload = json!({"repo": "o/p", "pr": n});
    for (k, v) in more.as_object().unwrap() {
        payload[k] = v.clone();
    }
    w.conn()
        .execute(
            "INSERT INTO events (kind, actor, run_id, payload_json) VALUES (?1, 'makibad', ?2, ?3)",
            params![kind, n, payload.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

fn status(w: &StateWriter, n: i64, status: &str, done: &str) {
    w.conn()
        .execute(
            "UPDATE runs SET status = ?2, completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?3)
             WHERE id = ?1",
            params![n, status, done],
        )
        .unwrap();
}

type Change = (&'static str, fn(&StateWriter));

/// Each changes what is followed or how, or what is scouted.
const CHANGES: &[Change] = &[
    ("a close", |w| {
        event(w, 1, "pr_closed", json!({}));
    }),
    ("a reopen", |w| {
        event(w, 1, "pr_reopened", json!({}));
    }),
    ("a new head", |w| {
        event(w, 1, "fix_pushed", json!({"head_oid": "h2"}));
    }),
    ("the first head again", |w| {
        event(w, 1, "fix_pushed", json!({"head_oid": "h"}));
    }),
    ("a CI result", |w| {
        event(
            w,
            1,
            "ci_completed",
            json!({"head_oid": "h", "status": "passed"}),
        );
    }),
    ("another CI result", |w| {
        event(
            w,
            1,
            "ci_completed",
            json!({"head_oid": "h", "status": "failed"}),
        );
    }),
    ("a watch begun again", |w| {
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'watching', finished_at = NULL WHERE pr = 1",
                [],
            )
            .unwrap();
    }),
    ("a watch ended", |w| {
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed',
                   finished_at = '2026-01-06T00:00:00.000Z' WHERE pr = 1",
                [],
            )
            .unwrap();
    }),
    ("a stay in the merge queue", |w| {
        event(w, 1, "merge_queue_entered", json!({"head": "h"}));
    }),
    ("its end", |w| {
        event(w, 1, "merge_dequeued", json!({"why": "left the queue"}));
    }),
    ("a merge act", |w| {
        event(w, 1, "merge_attempted", json!({"head": "h"}));
    }),
    ("its failure", |w| {
        w.conn()
            .execute(
                "INSERT INTO events (kind, run_id, payload_json)
                 SELECT 'merge_failed', 1, json_object('attempt', max(id)) FROM events
                 WHERE kind = 'merge_attempted'",
                [],
            )
            .unwrap();
    }),
    ("a run failed", |w| status(w, 1, "failed", "-1 hour")),
    ("a run closed long ago", |w| {
        status(w, 1, "completed", "-3 days")
    }),
    ("a dequeue as unmergeable", |w| {
        event(w, 1, "merge_dequeued", json!({"why": "unmergeable"}));
    }),
    ("its head told ready more than a day ago", |w| {
        event(
            w,
            1,
            "queue_readiness",
            json!({"head_oid": "h", "verdict": "ready"}),
        );
        w.conn()
            .execute(
                "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')
                 WHERE kind = 'queue_readiness'",
                [],
            )
            .unwrap();
    }),
    ("a request for a hand merge", |w| {
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status, context_json)
                 VALUES (1, 'merge', 'q', 'escalated', '{\"hand\": 1, \"repo\": \"o/p\", \"pr\": 1}')",
                [],
            )
            .unwrap();
    }),
    ("its end", |w| {
        w.conn()
            .execute("UPDATE pending SET status = 'withdrawn'", [])
            .unwrap();
    }),
    ("a run at work again", |w| {
        w.conn()
            .execute(
                "UPDATE runs SET status = 'in_use', completed_at = NULL WHERE id = 1",
                [],
            )
            .unwrap();
    }),
    ("a landing", |w| {
        event(w, 1, "pr_merged", json!({}));
    }),
];

#[test]
fn the_kept_lists_are_a_fresh_reads_after_each_kind_of_change_whoever_wrote_it() {
    for by_another in [true, false] {
        let l = Ledger::new();
        l.registered(1);
        l.registered(2);
        let mut last = l.kept(now_ms());
        assert_eq!((last.0.len(), last.1.len()), (2, 2));
        for (what, change) in CHANGES {
            let w = if by_another { &l.other } else { &l.w };
            change(w);
            let now = l.kept(now_ms());
            let c = l.w.conn();
            assert_eq!(now.0, followed(c, None).unwrap(), "{what}");
            assert_ne!(now, last, "{what} changes nothing here");
            last = now;
        }
    }
}

const DAY: i64 = 86_400_000;

/// Three days end, a second apart, and nothing is written: a run's day after its close, for a
/// follow (completed 1, abandoned 5) and for a failed run's scout (2), and a head's day after it
/// was told ready (3) or could not be judged (6). The clock then goes back before them. All of it
/// is in 1970, so a query that read the clock itself would follow and scout run 4 alone.
#[test]
fn a_follow_and_a_scout_end_with_their_day_and_a_clock_set_back_brings_them_back() {
    let l = Ledger::new();
    for n in 1..=6 {
        l.registered(n);
    }
    for (n, verdict) in [(3, "ready"), (6, "unknown")] {
        event(&l.w, n, "merge_dequeued", json!({"why": "unmergeable"}));
        event(
            &l.w,
            n,
            "queue_readiness",
            json!({"head_oid": "h", "verdict": verdict}),
        );
    }
    l.w.conn()
        .execute_batch(
            "UPDATE runs SET status = 'completed', completed_at = '1970-01-10T00:00:01.000Z'
             WHERE id = 1;
             UPDATE runs SET status = 'abandoned', completed_at = '1970-01-10T00:00:01.000Z'
             WHERE id = 5;
             UPDATE runs SET status = 'failed', completed_at = '1970-01-10T00:00:02.000Z'
             WHERE id = 2;
             UPDATE runs SET status = 'completed', completed_at = '1970-01-01T00:00:00.000Z'
             WHERE id IN (3, 6);
             UPDATE events SET occurred_at = '1970-01-10T00:00:03.000Z'
             WHERE kind = 'queue_readiness'",
        )
        .unwrap();
    let at = |now| {
        let (follows, scouted) = l.kept(now);
        let follows: Vec<i64> = follows.into_iter().map(|f| f.pr).collect();
        (follows, scouted)
    };
    let ends = |seconds: i64| 10 * DAY + seconds * 1000;
    let all = (vec![1, 3, 4, 5, 6], vec![1, 3, 4, 5, 6, 2]);
    let without_runs = (vec![3, 4, 6], vec![3, 4, 6, 2]);
    let without_failed = (vec![3, 4, 6], vec![3, 4, 6]);
    for (seconds, before, after) in [
        (1, all.clone(), without_runs.clone()),
        (2, without_runs, without_failed.clone()),
        (3, without_failed, (vec![4], vec![4])),
    ] {
        assert_eq!(at(ends(seconds) - 900), before);
        assert_eq!(at(ends(seconds) - 2), before);
        for near in -1..=1 {
            at(ends(seconds) + near);
        }
        assert_eq!(at(ends(seconds) + 2), after);
    }
    assert_eq!(at(ends(1) - 900), all, "a clock set back");
}

/// Another connection commits while a pass reads what it makes of the list.
#[test]
fn what_is_made_of_a_list_is_made_again_when_the_list_changed_meanwhile() {
    let l = Ledger::new();
    l.registered(1);
    let made_with = |change: &dyn Fn()| {
        let mut lists: Vec<Vec<i64>> = Vec::new();
        let (follows, last) = of_followed(&l.w, now_ms(), |follows| {
            lists.push(follows.iter().map(|f| f.pr).collect());
            if lists.len() == 1 {
                change();
            }
            Ok(follows.to_vec())
        })
        .unwrap();
        assert_eq!(follows, last);
        lists
    };
    assert_eq!(made_with(&|| {}), [vec![1]]);
    let another_event = || {
        event(&l.other, 1, "pr_read", json!({}));
    };
    assert_eq!(made_with(&another_event), [vec![1]], "the list is the same");
    let a_run = || {
        l.other
            .conn()
            .execute(
                "INSERT INTO runs (id, task_id, project_id, pattern, title, status)
                 VALUES (2, 't2', 1, 'B', 't', 'in_use')",
                [],
            )
            .unwrap();
        event(&l.other, 2, "pr_opened", json!({"head_oid": "h"}));
    };
    assert_eq!(made_with(&a_run), [vec![1], vec![1, 2]]);
}

/// auto_merge asks this on every tick for a head that waits to be asked for again after a merge
/// order, and gets no reading while the head is no candidate.
#[test]
fn where_a_head_is_read_is_found_without_reading_the_history_again() {
    let steps = |finished: i64| {
        let mut l = Ledger::new();
        l.registered(1);
        for n in 2..2 + finished {
            l.registered(n);
            status(&l.w, n, "completed", "-3 days");
        }
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let of = count.clone();
        l.w.conn_mut()
            .progress_handler(
                1,
                Some(move || {
                    of.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
        let one = || {
            assert!(
                reading_of(&l.w, Path::new("/nowhere"), "t1")
                    .unwrap()
                    .is_none()
            );
            count.swap(0, Ordering::Relaxed)
        };
        (one(), one())
    };
    let ((cold, warm), (cold_long, warm_long)) = (steps(20), steps(40));
    assert!(cold_long > cold, "cold: {cold} and {cold_long} steps");
    assert_eq!(warm, warm_long, "warm");
    assert!(warm > 0);
}

#[test]
fn a_row_whose_end_has_no_time_is_not_watched_again_and_holds_no_other_up() {
    let l = Ledger::new();
    l.unread(1);
    l.unread(2);
    l.w.conn()
        .execute("UPDATE pr_watches SET finished_at = NULL WHERE pr = 1", [])
        .unwrap();
    watch_again(&l.w, Duration::ZERO, 5).unwrap();
    assert_eq!((l.watched(1), l.watched(2)), (false, true));
}

/// What another connection commits after the pass read its rows, and before the transaction that
/// watches one again, is read there.
#[test]
fn a_row_no_longer_wanted_is_not_watched_again_on_a_kept_read() {
    let changes: [Option<(&str, Value)>; 5] = [
        None,
        Some(("pr_merged", json!({}))),
        Some(("pr_closed", json!({}))),
        Some(("fix_pushed", json!({"head_oid": "h2"}))),
        Some((
            "ci_watch_failed",
            json!({"head_oid": "h", "reason": "poller_crashed", "no_ci": true}),
        )),
    ];
    for change in changes {
        let l = Ledger::new();
        l.unread(1);
        let rows = ended_without_result(l.w.conn()).unwrap();
        assert_eq!(rows.len(), 1);
        let what = change.as_ref().map(|(kind, _)| *kind);
        if let Some((kind, more)) = change {
            event(&l.other, 1, kind, more);
        }
        watch_one_again(&l.w, &rows[0], 5).unwrap();
        assert_eq!(l.watched(1), what.is_none(), "after {what:?}");
    }
}

/// The row begun again by another path and ended again meanwhile has its own delay to wait for.
#[test]
fn another_activation_of_the_row_is_not_watched_again_on_a_kept_read() {
    for set in [
        "started_at = '2026-01-06T00:00:00.000Z'",
        "finished_at = '2026-01-06T00:00:00.000Z'",
        "conclusion = 'failed'",
    ] {
        let l = Ledger::new();
        l.unread(1);
        let rows = ended_without_result(l.w.conn()).unwrap();
        l.other
            .conn()
            .execute(&format!("UPDATE pr_watches SET {set}"), [])
            .unwrap();
        watch_one_again(&l.w, &rows[0], 5).unwrap();
        assert!(!l.watched(1), "{set}");
    }
}

#[test]
fn the_next_day_to_end_is_named_before_it_ends_and_not_after() {
    let l = Ledger::new();
    let c = l.w.conn();
    let ends = |now| day_ends(c, now).unwrap();
    assert_eq!(ends(0), i64::MAX);
    l.registered(1);
    c.execute(
        "UPDATE runs SET status = 'completed', completed_at = '1970-01-03T00:00:00.500Z'",
        [],
    )
    .unwrap();
    let end = 3 * DAY + 500;
    for now in [0, end - 1000, end - 1, end, end + 1] {
        assert_eq!(ends(now), end - 1, "at {now}");
    }
    assert_eq!(ends(end + 2), i64::MAX);
    event(&l.w, 1, "queue_readiness", json!({}));
    c.execute(
        "UPDATE events SET occurred_at = '1970-01-03T00:00:00.400Z'
         WHERE kind = 'queue_readiness'",
        [],
    )
    .unwrap();
    assert_eq!(ends(0), end - 101);
    assert_eq!(ends(end - 90), end - 1);
}
