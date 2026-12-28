//! Queue readiness (Issue 475): the readers and the decision.

use super::*;

/// When a head's first failed reading came back, and the peers it was read against (none: not
/// known), Issue 631.
pub(super) type Failing = (Instant, Option<Vec<super::ready::Peer>>);

/// A readiness reader: one per task, of one key, peers and mode.
pub(super) struct Reader {
    key: ReadKey,
    peers: Vec<super::ready::Peer>,
    held: bool,
    /// Issue 2394: the door stamp the reader's candidate had when it was started.
    door_stamp: i64,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) handle: Option<JoinHandle<()>>,
}

/// What a reader read, for the head and mode it was started for.
pub(super) struct ReadDone {
    pub(super) key: ReadKey,
    pub(super) task: String,
    pub(super) repo: String,
    pub(super) pr: i64,
    pub(super) head: String,
    pub(super) watch: bool,
    pub(super) result: std::result::Result<super::ready::Reading, String>,
}

/// What the loop decides for a head.
/// `own_checks`: the head's own check paths as its reading found them (Issue 567); empty when the
/// decision was made without a reading (a conflict decided at once).
pub(super) enum Decision {
    Ready {
        base_tip: String,
        ci_base: String,
        own_checks: Vec<String>,
    },
    Update {
        reason: &'static str,
        base_tip: Option<String>,
        ci_base: Option<String>,
        own_checks: Vec<String>,
        landings: Vec<super::ready::Landing>,
    },
    Unknown {
        reason: String,
    },
    /// Issue 573: the head conflicts with peers before it in the queue's order (`overlaps`, of
    /// the `peers` it was read against).
    Hold {
        base_tip: String,
        ci_base: String,
        own_checks: Vec<String>,
        peers: Vec<super::ready::Peer>,
        overlaps: Vec<super::ready::Overlap>,
    },
    /// Issue 573: a pull request the hold `hold` named landed (`pr` at `head`, the `pr_merged`
    /// `merged`, the conflict's `files`): the head is updated.
    Lifted {
        hold: i64,
        base_tip: Option<String>,
        pr: i64,
        head: String,
        merged: i64,
        files: Vec<String>,
    },
}

/// A reader's thread: read until a reading decides (a first judgement's reading, a watched one
/// that counts), sending each reading the loop needs; a failure is sent and read again. A head
/// with peers, or held, is read against its peers on its first reading (Issue 573).
fn read_ready(
    c: ReadyCand,
    mut covered: Option<String>,
    interval: Duration,
    cancel: &AtomicBool,
    tx: &Sender<(ReadDone, Vec<super::ready::Peer>, i64)>,
) {
    use super::ready::Reading;
    let watch = c.watches();
    let mut first = c.reads_peers();
    // The last reading sent was a failure: the next reading that succeeds is sent too, so the
    // loop's failure budget starts again.
    let mut failing = false;
    // Issue 919: the first reading that finds the base where it was covered is sent too, so the
    // loop counts the head's `ready` record as covered by this process.
    let mut sent_unchanged = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let peers = first.then_some(c.peers.as_slice());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::ready::read_with_peers_door(
                &c.dir,
                &c.f.task,
                &c.base,
                &c.branch,
                &c.head,
                covered.as_deref(),
                peers,
                &c.door,
                cancel,
            )
        }))
        .unwrap_or_else(|_| Err("the reading crashed".into()));
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let stop = match &result {
            Ok(Reading::Unchanged) if !sent_unchanged => {
                sent_unchanged = true;
                Some(false)
            }
            Ok(Reading::Unchanged | Reading::Stale) => failing.then_some(false),
            Ok(Reading::Read {
                base_tip, landings, ..
            }) => {
                if watch && landings.is_empty() {
                    covered = Some(base_tip.clone());
                    Some(false)
                } else {
                    Some(true)
                }
            }
            Ok(Reading::Overlaps {
                base_tip, landings, ..
            }) => {
                first = false;
                if watch && landings.is_empty() {
                    covered = Some(base_tip.clone());
                    Some(false)
                } else {
                    Some(true)
                }
            }
            Err(_) => Some(false),
        };
        if let Some(stop) = stop {
            failing = result.is_err();
            let done = ReadDone {
                key: c.key(),
                task: c.f.task.clone(),
                repo: c.f.repo.clone(),
                pr: c.f.pr,
                head: c.head.clone(),
                watch,
                result,
            };
            let _ = tx.send((done, c.peers.clone(), c.door_stamp));
            if stop {
                return;
            }
        }
        sleep_unless(cancel, interval);
    }
}

impl PrWatch {
    /// Write the readings that came back, decide each conflicting candidate, and give every other
    /// candidate whose merge state is read one reader (queue-ready.md section 3).
    pub(super) fn readiness(&mut self, w: &StateWriter) -> Result<()> {
        while let Ok(d) = self.ready_rx.try_recv() {
            self.ready_queued.push(d);
        }
        for (d, peers, stamp) in std::mem::take(&mut self.ready_queued) {
            // Issue 2394: a reading made before the person set one of the lists at the door is
            // dropped, not recorded: its base tip was judged by the old lists, and a reader of the
            // new stamp reads the head again.
            let now = match crate::daemon::gate::project_of(w.conn(), &d.task) {
                Ok(Some(slug)) => crate::daemon::design_approval::Door::stamp(w.conn(), &slug),
                Ok(None) => Ok(stamp),
                Err(e) => Err(e),
            };
            if now.as_ref().is_ok_and(|n| *n != stamp) {
                self.covered.remove(&told_key(&d.repo, d.pr, &d.head));
                continue;
            }
            self.reading_stamp = Some(stamp);
            let done = self.ready_done_against(w, &d, Some(&peers));
            self.reading_stamp = None;
            if let Err(e) = done {
                eprintln!(
                    "makibad: pr watch {}#{}: cannot record its queue readiness: {e}",
                    d.repo, d.pr
                );
                self.ready_queued.push((d, peers, stamp));
            }
        }
        let all = followed_kept(w)?;
        let candidates = ready_candidates_of(w.conn(), &self.repos, &all, all.clone())?;
        // What is kept of a head that is no longer a candidate goes with it.
        let still = |k: &(String, i64, String)| {
            candidates
                .iter()
                .any(|c| told_key(&c.f.repo, c.f.pr, &c.head) == *k)
        };
        self.covered.retain(|k, _| still(k));
        self.covered_door.retain(|k, _| still(k));
        // Issue 2394: what a base tip covered was judged by the lists of its time; a head's
        // coverage is dropped when the project's door stamp is not the one it was last seen under,
        // whether or not a reader of it lives.
        for c in &candidates {
            let k = told_key(&c.f.repo, c.f.pr, &c.head);
            if self.covered_door.insert(k.clone(), c.door_stamp) != Some(c.door_stamp) {
                self.covered.remove(&k);
            }
        }
        self.read_failing.retain(|k, _| still(k));
        self.gates.retain(|k, _| still(k));
        let mut wanted: Vec<ReadyCand> = Vec::new();
        for c in candidates {
            let key = told_key(&c.f.repo, c.f.pr, &c.head);
            // Issue 1589 (queue-ready.md section 16): a head with a hand-merge request, on a base
            // not known to have no merge queue, is kept for the person: only a conflict is
            // written for it, and no reader reads it.
            let no_queue = self.no_queue(&c.f.repo, c.f.pr);
            let kept = c.hand && !no_queue;
            // Issue 573 (queue-overlap.md section 3.5): a held head whose earlier pull request
            // landed is updated at once, from the ledger, whatever its merge state reads.
            if let Some(h) = c.held.as_ref().filter(|_| !kept)
                && let Some((pr, head, merged)) = landed_peer(w.conn(), &c.f.repo, h)?
            {
                let class = self
                    .merges
                    .get(&c.f.task)
                    .filter(|r| r.f == c.f && r.head.eq_ignore_ascii_case(&c.head))
                    .map_or_else(
                        || "unknown".to_string(),
                        |r| merge_class(&r.status, r.draft),
                    );
                let files = h
                    .holds
                    .iter()
                    .find(|(p, _, _)| *p == pr)
                    .map(|(_, _, f)| f.clone())
                    .unwrap_or_default();
                let d = Decision::Lifted {
                    hold: h.id,
                    base_tip: h.base_tip.clone(),
                    pr,
                    head,
                    merged,
                    files,
                };
                // Issue 1611: a head that reads conflicting is updated at once; no request for
                // the person's merge is written for it.
                if class == "conflict" || !self.gate_first(w, &c.key())? {
                    decide_for(w, &self.repos, &c.key(), None, no_queue, &class, &d)?;
                }
                continue;
            }
            let Some(r) = self.merges.get(&c.f.task).filter(|r| {
                r.f == c.f
                    && r.head.eq_ignore_ascii_case(&c.head)
                    && !began_before_ci(r, self.ci_seen.get(&key))
            }) else {
                continue;
            };
            let class = merge_class(&r.status, r.draft);
            if class == "unknown" || class == "draft" {
                continue;
            }
            if class == "conflict" {
                let tip = self
                    .covered
                    .get(&key)
                    .cloned()
                    .or_else(|| c.ready.clone().flatten())
                    .or_else(|| c.held.as_ref().and_then(|h| h.base_tip.clone()));
                let d = Decision::Update {
                    reason: "conflict",
                    base_tip: tip,
                    ci_base: None,
                    own_checks: Vec::new(),
                    landings: Vec::new(),
                };
                decide_for(w, &self.repos, &c.key(), None, no_queue, &class, &d)?;
                continue;
            }
            // Issue 1611: no reader while the gate is asked; its next reading decides.
            if !kept && !self.gating(&key) {
                wanted.push(c);
            }
        }
        let tasks: Vec<String> = self.readers.keys().cloned().collect();
        for task in tasks {
            let keep = self.readers.get(&task).is_some_and(|r| {
                !r.handle.as_ref().is_none_or(JoinHandle::is_finished)
                    && wanted.iter().any(|c| {
                        c.key() == r.key
                            && c.peers == r.peers
                            && c.held.is_some() == r.held
                            && c.door_stamp == r.door_stamp
                    })
            });
            // Issue 2394: a reader of a list the person has since set at the door is read again
            // whole: what its base tip covered is not known to hold.
            if !keep
                && let Some(r) = self.readers.get(&task)
                && let Some(c) = wanted.iter().find(|c| c.key() == r.key)
                && c.door_stamp != r.door_stamp
            {
                self.covered.remove(&told_key(&c.f.repo, c.f.pr, &c.head));
            }
            // A reader no longer wanted is told to stop and let go: it may be in a fetch, which
            // the loop does not wait for; what it still sends is checked again when written.
            if !keep && let Some(r) = self.readers.remove(&task) {
                r.cancel.store(true, Ordering::SeqCst);
            }
        }
        for c in wanted {
            if self.readers.contains_key(&c.f.task) {
                continue;
            }
            let key = told_key(&c.f.repo, c.f.pr, &c.head);
            let start = c
                .ready
                .clone()
                .or_else(|| c.held.as_ref().map(|h| h.base_tip.clone()));
            let covered = start
                .as_ref()
                .and_then(|tip| self.covered.get(&key).cloned().or_else(|| tip.clone()));
            let cancel = Arc::new(AtomicBool::new(false));
            let (task, read_key) = (c.f.task.clone(), c.key());
            let (peers, held, door_stamp) = (c.peers.clone(), c.held.is_some(), c.door_stamp);
            let handle = {
                let (tx, cancel, interval) =
                    (self.ready_tx.clone(), Arc::clone(&cancel), self.interval);
                std::thread::spawn(move || read_ready(c, covered, interval, &cancel, &tx))
            };
            self.readers.insert(
                task,
                Reader {
                    key: read_key,
                    peers,
                    held,
                    door_stamp,
                    cancel,
                    handle: Some(handle),
                },
            );
        }
        Ok(())
    }

    /// Whether the base branch of `repo#pr` is known to have no merge queue (Issue 1589).
    fn no_queue(&self, repo: &str, pr: i64) -> bool {
        self.queue_enabled.get(&(repo.to_lowercase(), pr)) == Some(&false)
    }

    /// Whether the gate is being asked about the head `key` now (Issue 1611).
    fn gating(&self, key: &(String, i64, String)) -> bool {
        self.gates
            .get(key)
            .is_some_and(|g| g.as_ref().is_some_and(|t| !t.is_finished()))
    }

    /// Issue 1611 (queue-ready.md section 17): whether a landing-driven update of `key`'s head
    /// waits for the gate. The gate is asked once, on a thread of its own, about a head it could
    /// leave to the person's merge alone: on a base not known to have no merge queue, with a
    /// passed diff review of its task (each cause of a hand-merge request needs one) and no merge
    /// hold. A request it writes keeps the head (Issue 1589); anything else, a failed read of
    /// GitHub included, leaves the update to the next reading.
    fn gate_first(&mut self, w: &StateWriter, key: &ReadKey) -> Result<bool> {
        let Some(door) = self.door.clone() else {
            return Ok(false);
        };
        let (f, head) = (&key.f, &key.head);
        let k = told_key(&f.repo, f.pr, head);
        if let Some(g) = self.gates.get_mut(&k) {
            if g.as_ref().is_some_and(JoinHandle::is_finished)
                && let Some(t) = g.take()
            {
                let _ = t.join();
            }
            return Ok(g.is_some());
        }
        if self.no_queue(&f.repo, f.pr)
            || super::door::newest_diff_review(w.conn(), &f.task, true)?.is_none()
            || super::auto_merge::standing_hold(w.conn(), &f.task, &f.repo, f.pr, head)?.is_some()
            // Issue 2476: nor while a question of a task that follows it waits for the person.
            || super::auto_merge::answer_waits(w.conn(), &f.repo, f.pr)?.is_some()
        {
            return Ok(false);
        }
        let (repos, f, head) = (self.repos.clone(), f.clone(), head.clone());
        let thread = std::thread::spawn(move || {
            let kept = |w: &StateWriter| hand_stands(w.conn(), &repos, &f, &head);
            if let Err(e) = door.judge_for_hand(&f.repo, f.pr, &head, kept) {
                eprintln!(
                    "makibad: pr watch {}#{}: the gate did not answer before its update: {e}",
                    f.repo, f.pr
                );
            }
        });
        self.gates.insert(k, Some(thread));
        Ok(true)
    }

    /// One reading, decided: a failure counts against the budget, a watched reading that finds
    /// nothing moves `covered`, anything else is decided. `peers`: those its reader was started
    /// for (Issue 631): a failure whose peers are no longer the head's is dropped before it
    /// counts, and other peers start the budget again.
    pub(super) fn ready_done_against(
        &mut self,
        w: &StateWriter,
        d: &ReadDone,
        peers: Option<&[super::ready::Peer]>,
    ) -> Result<()> {
        use super::ready::Reading;
        let key = told_key(&d.repo, d.pr, &d.head);
        // Issue 1589: a reading of a head kept for the person is dropped whole, also one that
        // would only count its `ready` record or move `covered`.
        let no_queue = self.no_queue(&d.repo, d.pr);
        if !no_queue && super::door::hand_requested(w.conn(), &d.repo, d.pr, &d.head)? {
            self.read_failing.remove(&key);
            return Ok(());
        }
        let decision = match &d.result {
            // Issue 573: a held head is never `unknown`, which no later reading judges again: its
            // update when a pull request it names lands is read from the ledger, not from git.
            Err(why) if d.watch && !d.key.watch => {
                eprintln!(
                    "makibad: pr watch {}#{}: queue readiness of a held head not read: {why}",
                    d.repo, d.pr
                );
                return Ok(());
            }
            Err(why) => {
                if let Some(p) = peers {
                    let now = ready_candidates(w.conn(), &self.repos, Some(&d.task))?
                        .into_iter()
                        .find(|c| c.key() == d.key);
                    // Dropped without touching the budget: one the head's peers started stays,
                    // and a failure against other peers starts it again below.
                    if now.is_none_or(|c| c.peers != p) {
                        eprintln!(
                            "makibad: pr watch {}#{}: queue readiness not read against the peers it has now: {why}",
                            d.repo, d.pr
                        );
                        return Ok(());
                    }
                }
                let against = peers.map(<[super::ready::Peer]>::to_vec);
                let failing = self
                    .read_failing
                    .entry(key.clone())
                    .or_insert_with(|| (Instant::now(), against.clone()));
                if failing.1 != against {
                    *failing = (Instant::now(), against);
                }
                if failing.0.elapsed() < self.budget {
                    eprintln!(
                        "makibad: pr watch {}#{}: queue readiness not read: {why}",
                        d.repo, d.pr
                    );
                    return Ok(());
                }
                Decision::Unknown {
                    reason: why.clone(),
                }
            }
            Ok(Reading::Read {
                base_tip,
                ci_base,
                own_checks,
                landings,
            }) => {
                self.read_failing.remove(&key);
                if !landings.is_empty() {
                    // A path every head counts names the reason; otherwise only landed tests
                    // count, for a head that changes a check (Issue 567).
                    let checks = landings
                        .iter()
                        .any(|l| l.paths.iter().any(|p| super::ready::counted_as_check(p)));
                    Decision::Update {
                        reason: if checks {
                            "checks_changed"
                        } else {
                            "tests_landed"
                        },
                        base_tip: Some(base_tip.clone()),
                        ci_base: Some(ci_base.clone()),
                        own_checks: own_checks.clone(),
                        landings: landings.clone(),
                    }
                } else if d.watch {
                    self.covered.insert(key, base_tip.clone());
                    return self.count_ready(w, &d.repo, d.pr, &d.head);
                } else {
                    Decision::Ready {
                        base_tip: base_tip.clone(),
                        ci_base: ci_base.clone(),
                        own_checks: own_checks.clone(),
                    }
                }
            }
            // Issue 573: a reading against the peers: a landing that counts updates, an overlap
            // holds, and none makes the head ready unless it was told ready already.
            Ok(Reading::Overlaps {
                base_tip,
                ci_base,
                own_checks,
                landings,
                peers,
                overlaps,
            }) => {
                self.read_failing.remove(&key);
                if !landings.is_empty() {
                    // As for `Read` (Issue 567).
                    let checks = landings
                        .iter()
                        .any(|l| l.paths.iter().any(|p| super::ready::counted_as_check(p)));
                    Decision::Update {
                        reason: if checks {
                            "checks_changed"
                        } else {
                            "tests_landed"
                        },
                        base_tip: Some(base_tip.clone()),
                        ci_base: Some(ci_base.clone()),
                        own_checks: own_checks.clone(),
                        landings: landings.clone(),
                    }
                } else if !overlaps.is_empty() {
                    if d.watch {
                        self.covered.insert(key.clone(), base_tip.clone());
                    }
                    Decision::Hold {
                        base_tip: base_tip.clone(),
                        ci_base: ci_base.clone(),
                        own_checks: own_checks.clone(),
                        peers: peers.clone(),
                        overlaps: overlaps.clone(),
                    }
                } else if d.key.watch {
                    self.covered.insert(key, base_tip.clone());
                    return self.count_ready(w, &d.repo, d.pr, &d.head);
                } else {
                    Decision::Ready {
                        base_tip: base_tip.clone(),
                        ci_base: ci_base.clone(),
                        own_checks: own_checks.clone(),
                    }
                }
            }
            // Issue 919: a watched reading that finds the base where it was covered covers the
            // head's `ready` record too.
            Ok(Reading::Unchanged) if d.watch => {
                self.read_failing.remove(&key);
                return self.count_ready(w, &d.repo, d.pr, &d.head);
            }
            Ok(_) => {
                self.read_failing.remove(&key);
                return Ok(());
            }
        };
        let read = match &d.result {
            Ok(Reading::Overlaps { peers, .. }) => Some(peers.as_slice()),
            // Issue 631: a failure was read against its reader's peers.
            Err(_) => peers.filter(|p| !p.is_empty()),
            _ => None,
        };
        // A reading decides only on the head's merge state now, read after its CI result: a draft
        // or a state not computed waits (the reader is started again once it is), and a conflict
        // is an update whatever the landings.
        let now = self
            .merges
            .get(&d.task)
            .filter(|r| {
                r.head.eq_ignore_ascii_case(&d.head) && !began_before_ci(r, self.ci_seen.get(&key))
            })
            .map(|r| merge_class(&r.status, r.draft));
        let Some(class) = now.filter(|c| c != "draft" && c != "unknown") else {
            return Ok(());
        };
        let decision = on_merge_state(decision, &class, self.covered.get(&key).cloned());
        if matches!(&decision, Decision::Update { reason, .. } if *reason != "conflict")
            && self.gate_first(w, &d.key)?
        {
            return Ok(());
        }
        let door = self.reading_stamp;
        if decide_for_door(
            w,
            &self.repos,
            &d.key,
            read,
            no_queue,
            &class,
            &decision,
            door,
        )? {
            self.read_failing.remove(&key);
            // Issue 919: a `ready` this process wrote counts, once committed. A failed read leaves
            // it uncounted (makibad does not ask for it) rather than deciding the reading again.
            if let Err(e) = self.count_ready(w, &d.repo, d.pr, &d.head) {
                eprintln!(
                    "makibad: pr watch {}#{}: cannot count its ready record: {e}",
                    d.repo, d.pr
                );
            }
        }
        Ok(())
    }
}

/// Whether the hand-merge request the gate has just written for `f` at `head`, in the caller's
/// transaction, is committed (Issue 1611): the same pull request and head are still a candidate
/// (not closed, replaced, pushed, queued or being updated, and not decided `update` or `unknown`
/// meanwhile), the request waits for it, the run is not abandoned and no merge hold stands.
fn hand_stands(c: &Connection, repos: &Path, f: &Followed, head: &str) -> crate::db::Result<bool> {
    let candidate = ready_candidates(c, repos, Some(&f.task))?
        .into_iter()
        .any(|n| n.hand && n.f == *f && n.head.eq_ignore_ascii_case(head));
    let abandoned: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1 AND status = 'abandoned')",
        [&f.task],
        |q| q.get(0),
    )?;
    Ok(candidate
        && !abandoned
        && super::auto_merge::standing_hold(c, &f.task, &f.repo, f.pr, head)?.is_none()
        // Issue 2476: nor a question escalated while the gate read GitHub.
        && super::auto_merge::answer_waits(c, &f.repo, f.pr)?.is_none())
}

/// A decision as the head's merge state `class` makes it: a conflict is an update, reason
/// `conflict`, whatever the reading found or failed to find (`covered`: the base tip a watching
/// reader last found nothing in).
pub(super) fn on_merge_state(d: Decision, class: &str, covered: Option<String>) -> Decision {
    if class != "conflict" {
        return d;
    }
    let (base_tip, ci_base, own_checks) = match d {
        Decision::Ready {
            base_tip,
            ci_base,
            own_checks,
        } => (Some(base_tip), Some(ci_base), own_checks),
        Decision::Update {
            base_tip,
            ci_base,
            own_checks,
            ..
        } => (base_tip, ci_base, own_checks),
        Decision::Unknown { .. } => (covered, None, Vec::new()),
        Decision::Hold {
            base_tip,
            ci_base,
            own_checks,
            ..
        } => (Some(base_tip), Some(ci_base), own_checks),
        Decision::Lifted { base_tip, .. } => (base_tip, None, Vec::new()),
    };
    Decision::Update {
        reason: "conflict",
        base_tip,
        ci_base,
        own_checks,
        landings: Vec::new(),
    }
}

/// Write one decision for `task` at `head` (queue-ready.md section 3.3): the `queue_readiness`
/// event, for `update` the `update` command (when the run has a code worktree), and one notice,
/// in one transaction, only while `head` is still a candidate in the same mode (`watched`).
/// Whether it was written. For a head with a hand-merge request, unless its base is known to
/// have no merge queue (`no_queue`), only an update for a conflict is written (Issue 1589).
/// `read`: what the reading was read against (Issue 573; none: against no peers).
/// A `ready`, `hold` or (Issue 631) `unknown` is written only while the candidate's peers are
/// those it was read against (with none read, only while it has no peers and is not held), and an
/// `unknown` read against peers records them (`peers`); a `hold` naming the same pull
/// requests and heads as the candidate's hold writes nothing; and a lifted hold only while that
/// hold is still the head's newest.
pub(super) fn decide_for(
    w: &StateWriter,
    repos: &Path,
    key: &ReadKey,
    read: Option<&[super::ready::Peer]>,
    no_queue: bool,
    class: &str,
    d: &Decision,
) -> Result<bool> {
    decide_for_door(w, repos, key, read, no_queue, class, d, None)
}

/// `decide_for` for a reading made under the door stamp `door` (Issue 2394): written only while
/// the project's stamp, read inside the transaction, is still that one.
#[allow(clippy::too_many_arguments)]
pub(super) fn decide_for_door(
    w: &StateWriter,
    repos: &Path,
    key: &ReadKey,
    read: Option<&[super::ready::Peer]>,
    no_queue: bool,
    class: &str,
    d: &Decision,
    door: Option<i64>,
) -> Result<bool> {
    let (task, watched) = (key.f.task.as_str(), key.watch);
    w.transaction(|w| {
        let Some(c) = ready_candidates(w.conn(), repos, Some(task))?
            .into_iter()
            .find(|c| c.key() == *key)
        else {
            return Ok(false);
        };
        if door.is_some_and(|s| s != c.door_stamp) {
            return Ok(false);
        }
        // Issue 1589: read inside the transaction, so a request made while a reader read holds.
        let conflict = matches!(
            d,
            Decision::Update {
                reason: "conflict",
                ..
            }
        );
        if c.hand && !no_queue && !conflict {
            return Ok(false);
        }
        let same_peers = match read {
            None => c.peers.is_empty() && c.held.is_none(),
            Some(p) => p == c.peers.as_slice(),
        };
        // A held head whose earlier pull request has landed is updated (`Lifted`, written by the
        // pass from the ledger), never told ready or held again by a reading.
        if matches!(d, Decision::Ready { .. } | Decision::Hold { .. })
            && let Some(h) = &c.held
            && landed_peer(w.conn(), &c.f.repo, h)?.is_some()
        {
            return Ok(false);
        }
        match d {
            Decision::Ready { .. } if !same_peers => return Ok(false),
            Decision::Hold { .. } if read.is_none() || !same_peers => return Ok(false),
            Decision::Hold { overlaps, .. } => {
                let mut set: Vec<(i64, String)> = overlaps
                    .iter()
                    .filter_map(|o| c.peers.iter().find(|p| p.pr == o.pr))
                    .map(|p| (p.pr, p.head.to_lowercase()))
                    .collect();
                set.sort();
                if c.held.as_ref().is_some_and(|h| h.set() == set) {
                    return Ok(false);
                }
            }
            Decision::Lifted { hold, .. } if c.held.as_ref().map(|h| h.id) != Some(*hold) => {
                return Ok(false);
            }
            Decision::Unknown { .. } if c.held.is_some() || !same_peers => return Ok(false),
            _ => {}
        }
        let (repo, pr, base) = (c.f.repo.as_str(), c.f.pr, c.base.as_str());
        let (verdict, reason, base_tip, ci_base, own_checks, landings) = match d {
            Decision::Ready {
                base_tip,
                ci_base,
                own_checks,
            } => (
                "ready",
                Value::Null,
                Some(base_tip.clone()),
                Some(ci_base.clone()),
                own_checks.clone(),
                Vec::new(),
            ),
            Decision::Update {
                reason,
                base_tip,
                ci_base,
                own_checks,
                landings,
            } => (
                "update",
                json!(reason),
                base_tip.clone(),
                ci_base.clone(),
                own_checks.clone(),
                landings.clone(),
            ),
            Decision::Unknown { reason } => (
                "unknown",
                json!(reason),
                None,
                None,
                Vec::new(),
                Vec::new(),
            ),
            Decision::Hold {
                base_tip,
                ci_base,
                own_checks,
                ..
            } => (
                "hold",
                json!("overlap"),
                Some(base_tip.clone()),
                Some(ci_base.clone()),
                own_checks.clone(),
                Vec::new(),
            ),
            Decision::Lifted { base_tip, .. } => (
                "update",
                json!("overlap_landed"),
                base_tip.clone(),
                None,
                Vec::new(),
                Vec::new(),
            ),
        };
        // At most three paths named, then "...".
        let few = |paths: &[String]| {
            let mut named: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
            if paths.len() > 3 {
                named.push("...");
            }
            named.join(", ")
        };
        let listed: Vec<Value> = landings
            .iter()
            .map(|l| json!({"sha": l.sha, "paths": l.paths}))
            .collect();
        let mut payload = json!({
            "repo": repo, "pr": pr, "head_oid": c.head, "task_id": task, "base": base,
            "base_tip": base_tip, "ci_base": ci_base, "merge_state": class, "verdict": verdict,
            "reason": reason, "landings": listed, "watched": watched, "command": Value::Null,
            "own_checks": own_checks, "rule": super::ready::RULE,
        });
        // Issue 573: the pull requests a hold names, each with the files of the conflict.
        let holding: Vec<(&super::ready::Peer, &Vec<String>)> = match d {
            Decision::Hold {
                peers, overlaps, ..
            } => overlaps
                .iter()
                .filter_map(|o| peers.iter().find(|p| p.pr == o.pr).map(|p| (p, &o.files)))
                .collect(),
            _ => Vec::new(),
        };
        if let Decision::Hold { .. } = d {
            payload["holds"] = holding
                .iter()
                .map(|(p, files)| {
                    json!({"pr": p.pr, "task": p.task, "head": p.head, "queued": p.queued,
                           "files": files})
                })
                .collect();
        }
        // Issue 631: an `unknown` read against peers names them, so a change of them judges the
        // head again (`unknown_released`).
        if let (Decision::Unknown { .. }, Some(read)) = (d, read) {
            payload["peers"] = read
                .iter()
                .map(|p| json!({"pr": p.pr, "head": p.head}))
                .collect();
        }
        if let Decision::Lifted {
            pr: after,
            head,
            merged,
            ..
        } = d
        {
            payload["after"] = json!({"pr": after, "head": head, "merged": merged});
        }
        let event = write_event(w, "queue_readiness", "makibad", Some(task), &payload)?;
        let short = |h: &str| h[..h.len().min(7)].to_string();
        let at = short(&c.head);
        let link = format!("https://github.com/{repo}/pull/{pr}");
        let lead = if watched {
            format!("{repo}#{pr} at {at} is no longer ready for the queue: ")
        } else {
            String::new()
        };
        let body = match d {
            Decision::Ready { ci_base, .. } => {
                let tests = if own_checks.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", and, as it changes a check ({}), it holds every landing since that added or changed a test",
                        few(&own_checks)
                    )
                };
                format!(
                    "{repo}#{pr} at {at} can be queued: its CI passed, the head holds {base} at {}, and no landing since changed what the checks check{tests}. {link}",
                    short(ci_base)
                )
            }
            Decision::Hold { .. } => {
                let with: Vec<String> = holding
                    .iter()
                    .map(|(p, files)| {
                        let place = if p.queued {
                            "in the merge queue"
                        } else {
                            "ready for the queue"
                        };
                        let what = if files.is_empty() {
                            "it conflicts (git names no file)".to_string()
                        } else {
                            format!("it conflicts in {}", few(files))
                        };
                        format!(
                            "{what} with {repo}#{} at {}, which is {place} before it",
                            p.pr,
                            short(&p.head)
                        )
                    })
                    .collect();
                let names: Vec<String> = holding.iter().map(|(p, _)| format!("#{}", p.pr)).collect();
                let verb = if names.len() > 1 { "land" } else { "lands" };
                format!(
                    "{lead}{repo}#{pr} at {at} is held from the merge queue: {}. makibad updates it when {} {verb}. {link}",
                    with.join("; "),
                    names.join(" and ")
                )
            }
            Decision::Update { .. } | Decision::Lifted { .. } => {
                let why = if let Decision::Lifted {
                    pr: after, files, ..
                } = d
                {
                    if files.is_empty() {
                        format!("{repo}#{after}, which it conflicted with, landed")
                    } else {
                        format!(
                            "{repo}#{after}, which it conflicted with in {}, landed",
                            few(files)
                        )
                    }
                } else if let Decision::Update {
                    reason: "conflict", ..
                } = d
                {
                    "it conflicts with its base (DIRTY)".to_string()
                } else {
                    let landings: &[super::ready::Landing] = match d {
                        Decision::Update { landings, .. } => landings,
                        _ => &[],
                    };
                    let ci_base = match d {
                        Decision::Update { ci_base, .. } => ci_base.as_deref(),
                        _ => None,
                    };
                    let named: Vec<String> = landings
                        .iter()
                        .map(|l| format!("{} ({})", short(&l.sha), few(&l.paths)))
                        .collect();
                    let since = ci_base.map(short).unwrap_or_default();
                    if matches!(d, Decision::Update { reason: "tests_landed", .. }) {
                        format!(
                            "it changes a check ({}), and landings since {base} at {since}, which the head holds, added or changed tests: {}",
                            few(&own_checks),
                            named.join(", ")
                        )
                    } else {
                        format!(
                            "landings since {base} at {since}, which the head holds, changed what the checks check: {}",
                            named.join(", ")
                        )
                    }
                };
                if c.has_worktree {
                    let args = json!({"task": task, "base": base, "repo": repo, "pr": pr,
                                      "head": c.head, "readiness": event});
                    w.conn().execute(
                        "INSERT INTO commands (actor, verb, args_json) VALUES ('makibad', 'update', ?1)",
                        [args.to_string()],
                    )?;
                    let command = w.conn().last_insert_rowid();
                    w.conn().execute(
                        "UPDATE events SET payload_json = json_set(payload_json, '$.command', ?1)
                         WHERE id = ?2",
                        params![command, event],
                    )?;
                    format!(
                        "{lead}makibad is updating {repo}#{pr} at {at} with {base} (update command {command}): {why}. It is not to be queued at this head; makibad records and watches the new head. {link}"
                    )
                } else {
                    format!(
                        "{lead}{repo}#{pr} at {at} needs {base} merged in ({why}), and its run has no code worktree, so makibad cannot update it: have the branch take {base} in, then record the new head. {link}"
                    )
                }
            }
            Decision::Unknown { reason } => format!(
                "makibad cannot judge whether {repo}#{pr} at {at} is ready for the queue: {reason}. Judge it by hand by this rule: {}. {link}",
                super::ready::RULE_TEXT
            ),
        };
        let told = super::door::notice(w, AGENT_SECRETARY, task, &body)?;
        // A ready head makibad will ask for itself leaves the secretary nothing to ask (Issue
        // 1571).
        if matches!(d, Decision::Ready { .. })
            && super::auto_merge::waiting(w.conn(), repo, pr, &c.head, None)?.is_some()
        {
            super::delivery::hold(w, told)?;
        }
        Ok(true)
    })
}
