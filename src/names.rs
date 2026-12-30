//! Package names inside the CLI.
//!
//! A package is `org/name` (two levels) or `@org.project.name` (three). The
//! registry's addresses, the store and the linked folders have room for an
//! organization and one more part, so there a three-level package is the pair
//! `(org, "project.name")`. This module calls that second part the wire name. A
//! two-level name never contains a dot, so the two kinds cannot be confused.
//!
//! Never pair `org` with a bare `.name` from a manifest, lockfile or registry
//! answer: for `@acme.net.http` that is `acme/http`, a different package.

use std::borrow::Cow;

use anyhow::{Result, bail};
use zed_interfaces::manifest::{PackageSection, is_slug};
use zed_interfaces::package_name::is_package_name_part;
use zed_interfaces::registry::{
    PackageMetadata, PackageSummary, PublishResponse, VersionMetadata, YankResponse,
};
use zed_interfaces::signing::{IndexAttestationV1, VersionAttestationV1};
use zed_interfaces::{LockedPackage, package_identity, package_wire_name};

/// Something that carries all levels of a package's name.
pub trait Named {
    fn levels(&self) -> (&str, Option<&str>, &str);

    fn wire_name(&self) -> Cow<'_, str> {
        let (_, project, name) = self.levels();
        package_wire_name(project, name)
    }

    /// The name a person writes, and the key in `[dependencies]`.
    fn key(&self) -> String {
        let (org, project, name) = self.levels();
        package_identity(org, project, name)
    }

    /// Every level is well formed, so the name is safe in a path.
    fn has_valid_name(&self) -> bool {
        is_pair(self.levels().0, &self.wire_name())
    }

    fn is(&self, org: &str, wire_name: &str) -> bool {
        self.levels().0 == org && self.wire_name() == wire_name
    }

    /// For formats that cannot carry a project yet: refuse the package rather
    /// than record it under another package's name.
    fn require_two_levels(&self, what: &str) -> Result<()> {
        if self.levels().1.is_some() {
            bail!(
                "{what} does not support three-level names yet, so `{}` cannot be used with it",
                self.key()
            );
        }
        Ok(())
    }
}

macro_rules! named {
    ($($kind:ty),* $(,)?) => {$(
        impl Named for $kind {
            fn levels(&self) -> (&str, Option<&str>, &str) {
                (&self.org, self.project.as_deref(), &self.name)
            }
        }
    )*};
}

named!(
    PackageSection,
    LockedPackage,
    PackageMetadata,
    PackageSummary,
    VersionMetadata,
    PublishResponse,
    YankResponse,
    VersionAttestationV1,
    IndexAttestationV1,
);

/// Split `org/name` or `@org.project.name` into the organization and the wire
/// name.
pub fn split(key: &str) -> Option<(&str, &str)> {
    let (org, name) = match key.strip_prefix('@') {
        Some(rest) => rest.split_once('.').filter(|(_, name)| name.contains('.')),
        None => key.split_once('/').filter(|(_, name)| !name.contains('.')),
    }?;
    is_pair(org, name).then_some((org, name))
}

/// [`split`], with an error that says what was expected.
pub fn parse(key: &str) -> Result<(&str, &str)> {
    let Some(pair) = split(key) else {
        bail!("invalid package spec `{key}` (expected `@org.project.name` or `org/name`)");
    };
    Ok(pair)
}

/// Split `acme/http@1.0.0` or `@acme.net.http@1.0.0` at the version's `@`,
/// which is never the first character.
pub fn split_version(text: &str) -> (&str, Option<&str>) {
    let found = text.char_indices().skip(1).find(|(_, c)| *c == '@');
    match found {
        Some((at, _)) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    }
}

/// Read a package someone typed, with an optional `@requirement`. The name is
/// checked; the requirement is not.
pub fn parse_spec(spec: &str) -> Result<(&str, Option<&str>)> {
    let (key, requirement) = split_version(spec.trim());
    let requirement = requirement.map(str::trim);
    if requirement == Some("") {
        bail!("empty requirement in package spec `{spec}`");
    }
    parse(key)?;
    Ok((key, requirement))
}

/// The inverse of [`split`].
pub fn join(org: &str, wire_name: &str) -> String {
    let (project, name) = levels(wire_name);
    package_identity(org, project.as_deref(), &name)
}

/// The project, if there is one, and the package's own name.
pub fn levels(wire_name: &str) -> (Option<String>, String) {
    match wire_name.split_once('.') {
        Some((project, name)) => (Some(project.to_string()), name.to_string()),
        None => (None, wire_name.to_string()),
    }
}

/// Whether both parts are well formed, and so safe in a path or an address.
pub fn is_pair(org: &str, wire_name: &str) -> bool {
    match wire_name.split_once('.') {
        Some((project, name)) => [org, project, name].into_iter().all(is_package_name_part),
        None => is_slug(org) && is_slug(wire_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_split_and_join() {
        for (key, org, name) in [
            ("acme/http-cli", "acme", "http-cli"),
            ("@acme.net.http_cli", "acme", "net.http_cli"),
        ] {
            assert_eq!(split(key), Some((org, name)));
            assert_eq!(join(org, name), key);
        }
    }

    #[test]
    fn a_requirement_follows_the_second_at_sign() {
        for (spec, key, requirement) in [
            ("acme/http", "acme/http", None),
            ("acme/http@^1.2", "acme/http", Some("^1.2")),
            ("@acme.net.http", "@acme.net.http", None),
            ("@acme.net.http@ 1.0.0", "@acme.net.http", Some("1.0.0")),
        ] {
            assert_eq!(parse_spec(spec).unwrap(), (key, requirement));
        }
        for spec in ["", "@", "acme/http@", "@acme.net.http@", "@acme.net@1"] {
            assert!(parse_spec(spec).is_err(), "{spec}");
        }
    }

    #[test]
    fn a_name_has_one_spelling_and_cannot_leave_its_folder() {
        for key in [
            "acme/net.http",
            "@acme/net.http",
            "@acme.http",
            "@acme.net.http.extra",
            "acme.net.http",
            "@acme.net/x.http",
            "@acme...",
            "@acme.net.",
            "acme/..",
            "acme/a/b",
            "../x",
            "@Acme.net.http",
            "@acme.'n.t'.http",
            "",
        ] {
            assert_eq!(split(key), None, "{key}");
        }
    }
}
