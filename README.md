# makiba

makiba is an organization of Claude Code agents in which the person talks to one secretary and nothing else.
The person asks the secretary, is asked by the secretary and gets results from the secretary; never from a worker.
makiba is a single binary written in Rust, and its dispatcher (`makibad`) is code; the secretary and the workers are interactive Claude Code sessions in terminals.
The terminals run on herdr-core, behind one module so that it can be replaced.

To run it on your own repository, follow [Start on your own repository](docs/start-on-your-own-repository.md).

## What makiba is for

- One person, on their own Linux or macOS machine, working on their own GitHub repositories. Under Windows, the Linux build runs in WSL. On macOS only parts have been tried: [the start page](docs/start-on-your-own-repository.md#10-what-was-tried-on-a-mac) says which, and on which processor.
- You talk to the secretary in plain words. It writes the Issues, proposes a range of them to work on, and asks you what only you can decide.
- `makibad` starts one worker per task, each a Claude Code session in a git worktree of its own. In a repository with CI, a code task is test-first: its first commit is a test that fails, and the fix comes after.
- No agent pushes or merges by itself. `makibad` pushes a worker's branch, never forced, and lands a pull request only through its gate. In a repository with CI, the gate needs passed CI at the exact head and the test-first proof ([docs/start-on-your-own-repository.md](docs/start-on-your-own-repository.md), section 5; [docs/acceptance-check.md](docs/acceptance-check.md) describes the acceptance check makiba's own CI runs). In a repository without CI, or whose workflows only publish, there is no test commit and a pull request lands only when you approve it ([docs/start-on-your-own-repository.md](docs/start-on-your-own-repository.md), section 5).
- You approve with your own key, from your own shell or on [the screen](#the-screen): a range, a design `makibad` does not approve by itself, a merge, a file the push refuses (`makiba admit`) and a file the secretary asks to hand a task (`makiba transfer`). You can also answer a question with "explain" to have it put more plainly. Under the default merge approval mode, `human`, that is every merge. Under `acceptance` it is only a merge the gate warns about.
- `makiba setup OWNER/NAME` prepares a repository with one answer.

## What it is not for

- Windows itself: the release targets are `linux-x86_64`, `linux-aarch64`, `macos-aarch64` and `macos-x86_64` ([docs/installing.md](docs/installing.md)).
- Repositories outside GitHub: a project is always `OWNER/NAME` on github.com.
- Agents other than Claude Code, or a machine without the GitHub CLI logged in.
- Several people sharing one organization: there is one person, with one key.
- Merging in a repository without CI on its own: such a pull request lands only when you approve it ([docs/start-on-your-own-repository.md](docs/start-on-your-own-repository.md), section 5).

## The screen

makiba has a screen for you: [makiba-screen](https://github.com/suisya-systems/makiba-screen), a mod of [herdr-app](https://github.com/herdrdev/herdr-app). It shows what waits for your answer, the merges and ranges, the Issues ready to start, task history and the secretary's terminal. On your press, and only then, it can answer a question, approve a range or a merge, register a proposed repository, send the secretary a request, resume a paused range, and restart or update makiba. makiba works without it. Its README holds the install steps: they have been tried for herdr-app on Windows with makiba in WSL; the Linux and macOS steps have not been tried on a real host.

![The screen on made-up data: counts at the top; projects and views on the left; two questions, a range waiting for approval and the tasks of a range in the middle; Issues ready to start on the right](https://raw.githubusercontent.com/suisya-systems/makiba-screen/main/docs/screenshot/screen.png)

## Reading on

- [docs/installing.md](docs/installing.md): install, update, and how a release is checked and made.
- [docs/threat-model.md](docs/threat-model.md): for a security reader new to makiba, what it protects, from whom, by what, and where that protection ends.
- [docs/goals.md](docs/goals.md): makiba's own goal ledger, an example of the format.
- [docs/acceptance-check.md](docs/acceptance-check.md): the acceptance check makiba's own CI runs, how a pull request to makiba proves it is test-first.
- [makiba-records](https://github.com/suisya-systems/makiba-records/tree/moved-2026-12-08/docs/design): the design documents, kept as dated decision records in their own repository, among them [the plan](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/plan.md) and [the specification](https://github.com/suisya-systems/makiba-records/blob/moved-2026-12-08/docs/design/spec.md). A `docs/design/...` path anywhere in this repository names a file there. The code and the tests, not these records, say what makiba does.

## License

makiba is released under the MIT License; see [LICENSE](LICENSE).
