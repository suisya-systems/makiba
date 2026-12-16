# makiba

Nothing outside this repository builds against the `makiba` crate: it is not published
(`publish = false` in Cargo.toml), and its library exists for the binary and the tests here. A
moved or removed item's old path inside the crate need not stay re-exported once no file of the
repository names it.
