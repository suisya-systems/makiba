//! The one herdr-core release makiba runs against. The pin moves on purpose and rarely:
//! see docs/upgrading-the-base.md. `scripts/install-base.sh` reads `PINNED` from this file.

use super::{BaseError, BaseInfo};

/// The pinned release: the one the design was read against and the probes were run on.
pub const PINNED: &str = "0.1.22";
/// The supported range, as written in messages: the pin and the newer releases of its line, which
/// start with a warning when their schema has what makiba uses (docs/upgrading-the-base.md).
pub const SUPPORTED: &str = ">=0.1.22,<0.2.0";

/// Parse `major.minor.patch` and nothing else: a pre-release or build suffix is refused.
fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.trim().split('.').map(|p| {
        let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| p.parse::<u64>().ok()).flatten()
    });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// Accept `found` only if it is the pinned release or a newer release of the same
/// `major.minor` line.
pub fn check(found: &str) -> Result<(), BaseError> {
    if is_supported(found) {
        return Ok(());
    }
    Err(BaseError::UnsupportedVersion {
        found: found.to_string(),
        supported: SUPPORTED.to_string(),
    })
}

fn is_supported(found: &str) -> bool {
    match (parse(found), parse(PINNED)) {
        (Some(f), Some(p)) => f.0 == p.0 && f.1 == p.1 && f.2 >= p.2,
        _ => false,
    }
}

/// `found` is a supported release newer than the pin: it needs the schema check and a warning.
pub fn is_newer_same_line(found: &str) -> bool {
    is_supported(found) && parse(found) != parse(PINNED)
}

/// The warning `makiba up` gives when the running core is newer than the pin.
pub fn warning(found: &str) -> String {
    format!(
        "the base runs {found}, newer than {PINNED}, which this makiba pins: it starts because \
         the base's schema has every operation and field makiba uses (docs/upgrading-the-base.md)"
    )
}

/// How `found` compares with `PINNED`, or `None` when `found` is not plain `major.minor.patch`
/// (a pre-release or build suffix, or anything else `parse` refuses).
pub fn compare_with_pinned(found: &str) -> Option<std::cmp::Ordering> {
    Some(parse(found)?.cmp(&parse(PINNED)?))
}

/// Run `hello` and refuse its answer unless the version is supported. Callers use `?` on the
/// result, so no other call is made on an unsupported base. M0-3 wires `Base::hello()` to this.
pub fn checked_hello(
    hello: impl FnOnce() -> Result<BaseInfo, BaseError>,
) -> Result<BaseInfo, BaseError> {
    let info = hello()?;
    check(&info.version)?;
    Ok(info)
}

/// Like `checked_hello`, and a release newer than the pin is also read through `schema` (the
/// running core's own definition): it is refused, naming what is missing, unless every operation
/// and field makiba uses is there. The pinned release is not read.
pub fn checked_hello_with_schema(
    hello: impl FnOnce() -> Result<BaseInfo, BaseError>,
    schema: impl FnOnce() -> Result<serde_json::Value, BaseError>,
) -> Result<BaseInfo, BaseError> {
    let info = checked_hello(hello)?;
    if is_newer_same_line(&info.version) {
        let refuse = |message: String| {
            // The hint carries the version the refusal is about (`schema_refusal_version`).
            BaseError::Other(super::Detail {
                kind: SCHEMA_KIND.into(),
                message,
                hint: Some(info.version.clone()),
            })
        };
        let def = schema().map_err(|e| {
            refuse(format!(
                "the base {} is newer than {PINNED} and its schema cannot be read: {e}",
                info.version
            ))
        })?;
        let missing = super::compat::problems(&def);
        if !missing.is_empty() {
            return Err(refuse(format!(
                "the base {} is newer than {PINNED} and lacks what makiba uses: {}",
                info.version,
                missing.join("; ")
            )));
        }
    }
    Ok(info)
}

/// The `kind` of the refusal of a newer release whose schema lacks what makiba uses or cannot be
/// read.
pub const SCHEMA_KIND: &str = "schema";

/// The version a schema refusal is about, so that a caller that needs only the version (`makiba
/// base upgrade`) still has it.
pub fn schema_refusal_version(d: &super::Detail) -> Option<&str> {
    (d.kind == SCHEMA_KIND)
        .then_some(d.hint.as_deref())
        .flatten()
}
