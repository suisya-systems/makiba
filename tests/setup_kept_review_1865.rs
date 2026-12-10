//! Issue 1865, diff review round 1: a kept read keeps a default branch with any name git allows,
//! and a signers file GitHub sends without its content (a large one) is read raw at the commit
//! read, never taken as empty.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers the
//! reads the apply makes and logs each write.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

const OTHER: &str = "alice ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIALICE";
const LINE: &str = "person ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPERSON";

fn door() -> (tempfile::TempDir, Door, String) {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    (
        tmp,
        Door::new(w, Arc::new(Stub::new()), "fake".into()),
        person,
    )
}

/// `setup propose` of acme/shop with the fields `extra`: the kept read, or the refusal.
fn propose(d: &Door, key: &str, extra: Value) -> Result<Value, String> {
    let mut args = json!({"action": "propose", "repo": "acme/shop", "slug": "shop",
        "register": true, "add_owner": true, "owners_read": "", "hosts_read": "",
        "hosts": [], "notes": []});
    for (k, v) in extra.as_object().unwrap() {
        args[k] = v.clone();
    }
    d.handle(Some(key), "setup", args, None, false)
        .map_err(|e| e.message)
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[test]
fn a_branch_name_git_allows_is_kept_and_one_it_refuses_is_not() {
    let (_t, d, key) = door();
    for branch in ["release+stable", "main", "r\u{e9}lease/1.0"] {
        let r = propose(&d, &key, json!({"branch": branch, "ruleset": true}));
        assert!(r.is_ok(), "{branch}: {r:?}");
    }
    for branch in ["", "-main", "a b", "a~1", "a:b", "a\u{7}b"] {
        let r = propose(&d, &key, json!({"branch": branch, "ruleset": true}));
        assert!(r.is_err(), "{branch:?}: {r:?}");
    }
}

#[test]
fn a_large_signers_file_is_read_raw_at_the_commit_and_kept() {
    let (_t, d, key) = door();
    let pull = json!({"trust_list": null, "signers": "s-1", "line": "unknown"});
    let kept = propose(
        &d,
        &key,
        json!({"branch": "main", "commit": "c1", "pull": pull}),
    )
    .unwrap();
    let read = kept["read"].as_i64().unwrap();
    let dir = common::exe::private_folder("kept-review-gh");
    let gh = dir.path().join("gh");
    let log = dir.path().join("log");
    let size = OTHER.len() + 1;
    common::exe::write(
        &gh,
        format!(
            "#!/bin/sh\n\
             case \" $* \" in *' -X '*) printf '%s\\n' \"$*\" >> '{log}'; echo '{{\"html_url\": \"u\"}}'; exit 0;; esac\n\
             case \"$*\" in\n\
             *'repos/acme/shop') echo '{{\"default_branch\": \"main\"}}';;\n\
             *'vnd.github.raw contents/.github/acceptance-approvers?ref=c1'*|*'vnd.github.raw repos/acme/shop/contents/.github/acceptance-approvers?ref=c1') printf '%s\\n' '{OTHER}';;\n\
             *'contents/.github/acceptance-approvers?ref=c1') echo '{{\"sha\": \"s-1\", \"size\": {size}, \"encoding\": \"none\", \"content\": \"\"}}';;\n\
             *'pulls?head='*) echo '[]';;\n\
             *) echo 'gh: Not Found (HTTP 404)' >&2; exit 1;;\n\
             esac\n",
            log = log.display()
        ),
    );
    let mut call = |verb: &str, args: Value| {
        d.handle(Some(&key), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut out = Vec::new();
    let r = setup::apply_read_offering(
        "acme/shop",
        "shop",
        read,
        true,
        &gh.display().to_string(),
        &Offer {
            signer: Ok(LINE.into()),
        },
        &mut call,
        &mut "".as_bytes(),
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    let writes = std::fs::read_to_string(&log).unwrap_or_default();
    let put = writes
        .lines()
        .find(|w| w.contains("-X PUT") && w.ends_with("contents/.github/acceptance-approvers"))
        .unwrap_or_else(|| panic!("no write of the signers file: {writes}\n{out}"));
    let content = format!(
        "-f content={} ",
        base64(format!("{OTHER}\n{LINE}\n").as_bytes())
    );
    assert!(put.contains(&content), "{put}");
    assert!(put.contains("-f sha=s-1 "), "{put}");
}
