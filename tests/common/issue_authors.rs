//! Who wrote an Issue (Issue 2884), answered for a test whose `gh` stand-in knows only its own
//! calls: `answers` puts the answers of the two new calls into the stand-in's text.
//!
//! Every Issue asked is by account 1, unedited, with the comments `C1` and `C2` by account 1; the
//! account `gh` is signed in with is account 1. Only a call whose whole argument list has the
//! form makibad sends is answered, and only of an Issue the file says its stand-in has (`Known`):
//! any other is refused with an exit code, so the read or the dispatch that asked fails. Each such
//! call is a line of the file `authors-calls` beside the stand-in. Every other call goes on to the
//! stand-in itself.

/// The Issues a file's stand-in has.
pub enum Known<'a> {
    /// Those in its answer folder of the repository, `$FAKE_GH_DIR/<o>_<n>` or
    /// `$FAKE_GH_DIR/<n>`.
    PerRepository,
    /// Those in its one answer folder, `$FAKE_GH_DIR`, whatever the repository.
    Flat,
    /// These, each a repository `<o>/<n>` and numbers.
    These(&'a [(&'a str, &'a [i64])]),
}

/// The account of `gh`, and the author of every text.
const WHO: &str = r#"{"__typename":"User","databaseId":1}"#;

/// `script`, a stand-in `gh` that starts with `#!/bin/sh`, with the answers after its first line.
pub fn answers(script: &str, known: Known) -> String {
    let rest = script
        .strip_prefix("#!/bin/sh\n")
        .expect("a stand-in starts with #!/bin/sh");
    // `has <owner> <name> <n>`: whether the stand-in has the Issue.
    let has = match known {
        Known::PerRepository => {
            r#"in_folder "$FAKE_GH_DIR/$1_$2" "$3" || in_folder "$FAKE_GH_DIR/$2" "$3""#.to_string()
        }
        Known::Flat => r#"in_folder "$FAKE_GH_DIR" "$3""#.to_string(),
        Known::These(these) => {
            let mut cases = String::new();
            for (repo, numbers) in these {
                for n in *numbers {
                    cases.push_str(&format!("{repo}#{n}) return 0 ;; "));
                }
            }
            format!(r#"case "$1/$2#$3" in {cases}esac; return 1"#)
        }
    };
    format!(
        r##"#!/bin/sh
authors_log="${{0%/*}}/authors-calls"
authors_refuse() {{ echo "refused: $1" >> "$authors_log"; echo "unexpected call: $1" >&2; exit 3; }}
in_folder() {{
  [ -e "$1/issue-$2.json" ] || [ -e "$1/$2.json" ] || {{
    for f in "$1/issue-open.json" "$1/open.json"; do
      if [ -e "$f" ] && grep -Eq "\"number\": ?$2[,}}]" "$f"; then return 0; fi
    done
    return 1
  }}
}}
has() {{ {has}; }}
if [ "$1" = api ] && [ "$*" = "api --hostname github.com user" ]; then
  echo "user" >> "$authors_log"
  echo '{{"id":1,"type":"User"}}'; exit 0
fi
if [ "$1 $2" = "api graphql" ]; then
  [ "$3 $4 $5" = "--hostname github.com -f" ] || authors_refuse "$*"
  case "$6" in "query=query(\$owner:String!,\$name:String!,"*"issueOrPullRequest(number:"*) ;; *) authors_refuse "$*" ;; esac
  [ "$7 $9" = "-f -f" ] || authors_refuse "$*"
  case "$8" in owner=?*) owner=${{8#owner=}} ;; *) authors_refuse "$*" ;; esac
  case "${{10}}" in name=?*) name=${{10#name=}} ;; *) authors_refuse "$*" ;; esac
  shift 10
  none='{{"totalCount":0,"pageInfo":{{"hasNextPage":false}},"nodes":[]}}'
  comment() {{ printf '{{"id":"%s","author":{WHO},"lastEditedAt":null}}' "$1"; }}
  i=0; out=
  while [ $# -gt 0 ]; do
    [ "$1" = -F ] || authors_refuse "$*"
    case "$2" in "n$i="?*) n=${{2#*=}} ;; *) authors_refuse "$*" ;; esac
    has "$owner" "$name" "$n" || authors_refuse "$owner/$name#$n is not there"
    echo "issue $owner/$name#$n" >> "$authors_log"
    out="$out${{out:+,}}\"i$i\":{{\"number\":$n,\"author\":$(echo '{WHO}'),\"lastEditedAt\":null,\"userContentEdits\":$none,\"timelineItems\":$none,\"comments\":{{\"nodes\":[$(comment C1),$(comment C2)]}}}}"
    i=$((i+1)); shift 2
  done
  [ $i -gt 0 ] || authors_refuse "no Issue"
  printf '%s\n' "{{\"data\":{{\"repository\":{{$out}}}}}}"; exit 0
fi
{rest}"##
    )
}
