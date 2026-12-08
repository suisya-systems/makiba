| Kind | Written when | Payload |
| --- | --- | --- |
| `release_read` | a `makibad` whose door can upgrade it read the newest release (at its start, then once a day) and the version differs from the one this start wrote last (Issue 1588). It reads `latest/download/manifest.json` under `MAKIBA_RELEASES_URL`, else under the releases of makiba, with `curl`, else `wget`; a read that fails, an answer over 64 KiB or no `X.Y.Z` gives no version, and so a first read that gives none writes nothing | `pid`, `version` (`X.Y.Z`, or null when the read gave none after one that did) |
