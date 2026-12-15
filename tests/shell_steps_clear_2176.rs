//! Issue 2176: a step for the person's own shell may clear a list (`network_hosts` and the like
//! take an empty value): its command holds the word `''`, and it leaves the person's list once
//! the setting reads empty. Clearing a list that reads empty already asks nothing of the person.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::shell_step;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::Arc;

const LINE: &str = "makiba config set network_hosts '' --project p";

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    secretary: String,
    person: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some("sp1")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            secretary,
            person,
        }
    }

    fn clear_step(&self) -> Result<Value, ErrorKind> {
        let args = json!({"action": "shell_step", "step": "setting", "key": "network_hosts",
                          "value": "", "project": "p", "why": "the hosts are no longer needed"});
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .map_err(|e| e.kind)
    }

    fn set(&self, value: &str) {
        let args = json!({"action": "set", "key": "network_hosts", "value": value, "project": "p"});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "{r:?}");
    }

    fn status(&self, id: i64) -> String {
        self.w
            .conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

#[test]
fn a_step_that_clears_a_list_is_shown_with_an_empty_word_and_leaves_once_it_reads_empty() {
    assert_eq!(
        shell_step::setting_line("network_hosts", "", Some("p")).as_deref(),
        Some(LINE)
    );
    let o = Org::new();
    o.set("a.example");
    let r = o.clear_step().unwrap();
    assert_eq!(r["command"], LINE, "{r}");
    let id = r["id"].as_i64().unwrap();
    assert_eq!(o.status(id), "escalated");
    assert_eq!(shell_step::settle(&o.w).unwrap(), 0);

    o.set("");
    assert_eq!(shell_step::settle(&o.w).unwrap(), 1);
    assert_eq!(o.status(id), "withdrawn");
}

#[test]
fn clearing_a_list_that_reads_empty_is_refused() {
    let o = Org::new();
    assert_eq!(o.clear_step().err(), Some(ErrorKind::Conflict));
    o.set("a.example");
    o.set("");
    assert_eq!(o.clear_step().err(), Some(ErrorKind::Conflict));
}
