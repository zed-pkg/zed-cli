//! Package names inside the CLI.
//!
//! A package is `org/name` (two levels) or `@org.project.name` (three). The
//! packages of a domain's owner have no `@`: `com.example.project.name` belongs
//! to the organization `com.example`. The registry's addresses and the linked
//! folders have room for an organization and one more part, so there a
//! three-level package is the pair `(org, "project.name")`. This module calls
//! that second part the wire name. A
//! two-level name never contains a dot, so the two kinds cannot be confused.
//! A package of another registry, such as `npm/@types/node`, keeps its exact
//! name everywhere else; its wire name is that name encoded, `z1_...`. Its
//! folder is spelled another way, [`Named::folder_name`], because encoded names
//! can differ in letter case alone.
//!
//! Never pair `org` with a bare `.name` from a manifest, lockfile or registry
//! answer: for `@acme.net.http` that is `acme/http`, a different package.

use std::borrow::Cow;

use anyhow::{Result, bail};
use zed_interfaces::manifest::{PackageSection, is_slug};
use zed_interfaces::other_registry::{
    OTHER_REGISTRIES, decode_other_registry_name, encode_other_registry_name,
    is_other_registry_name, other_registry_folder_name,
};
use zed_interfaces::package_name::{
    PackageName, PackageOwnerKind, is_package_name_part, is_package_owner, package_folder_name,
};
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

    /// The package's folder inside its org's folder. An error for a malformed
    /// name, which could point anywhere on disk.
    fn folder_name(&self) -> Result<Cow<'_, str>> {
        if !self.has_valid_name() {
            bail!(
                "invalid package name `{}`; refusing to use it as a folder",
                self.key()
            );
        }
        let (_, project, name) = self.levels();
        Ok(package_folder_name(project, name))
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

/// Split `org/name`, `@org.project.name`, `com.example.project.name` or another
/// registry's exact name into the organization and the wire name.
pub fn split(key: &str) -> Option<(&str, Cow<'_, str>)> {
    let Some((org, name)) = key.split_once('/') else {
        let name = PackageName::parse(key).ok()?;
        let wire = key.len() - name.project().len() - 1 - name.package().len();
        // Only a short name's `@` is not part of its organization.
        let org = usize::from(name.owner_kind() == PackageOwnerKind::Github);
        return Some((&key[org..wire - 1], Cow::Borrowed(&key[wire..])));
    };
    if !is_slug(name) {
        let wire =
            is_other_registry_name(org, name).then(|| encode_other_registry_name(name))??;
        return Some((org, Cow::Owned(wire)));
    }
    is_pair(org, name).then_some((org, Cow::Borrowed(name)))
}

/// [`split`], with an error that says what was expected.
pub fn parse(key: &str) -> Result<(&str, Cow<'_, str>)> {
    let Some(pair) = split(key) else {
        bail!(
            "invalid package spec `{key}` (expected `@org.project.name`, `com.example.project.name` for the owner of example.com, `org/name`, or another registry's exact name, as in `npm/@types/node`)"
        );
    };
    Ok(pair)
}

/// Split `acme/http@1.0.0` or `@acme.net.http@1.0.0` at the version's `@`,
/// which never starts the text or a part after a slash, as in `npm/@types/node`.
pub fn split_version(text: &str) -> (&str, Option<&str>) {
    let found = text
        .match_indices('@')
        .map(|(at, _)| at)
        .find(|at| *at > 0 && !text[..*at].ends_with('/'));
    match found {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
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
        None => (
            None,
            decode_other_registry_name(wire_name).unwrap_or_else(|| wire_name.to_string()),
        ),
    }
}

/// The folder for a wire name from [`split`]; see [`Named::folder_name`].
pub fn folder(wire_name: &str) -> Cow<'_, str> {
    decode_other_registry_name(wire_name)
        .and_then(|name| other_registry_folder_name(&name))
        .map_or(Cow::Borrowed(wire_name), Cow::Owned)
}

/// The folder below `node_modules` with this organization's packages. npm needs
/// an `@` in front of every one.
pub fn npm_scope(org: &str) -> String {
    format!("@{}", org.trim_start_matches('@'))
}

/// Whether both parts are well formed, and so safe in a path or an address.
pub fn is_pair(org: &str, wire_name: &str) -> bool {
    if OTHER_REGISTRIES.contains(&org) {
        let name = decode_other_registry_name(wire_name);
        return is_other_registry_name(org, name.as_deref().unwrap_or(wire_name));
    }
    match wire_name.split_once('.') {
        Some((project, name)) => {
            is_package_owner(org) && is_package_name_part(project) && is_package_name_part(name)
        }
        None => is_slug(org) && is_slug(wire_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_name_never_becomes_a_folder() {
        let version = |org: &str, name: &str| -> VersionMetadata {
            serde_json::from_value(serde_json::json!({
                "org": org, "name": name, "version": "1.0.0", "sha256": "0".repeat(64),
                "size": 1, "format": "tar.gz", "vcs_tag": "1.0.0", "download_url": "",
                "published_at": "2026-12-31T00:00:00Z",
            }))
            .unwrap()
        };
        for (org, name) in [
            ("npm", "../../etc"),
            ("npm", "a/../b"),
            ("acme", "../../etc"),
            ("acme", "@types/node"),
            ("..", "http"),
            ("", "http"),
        ] {
            let error = version(org, name).folder_name().unwrap_err().to_string();
            assert!(error.contains("refusing to use it"), "{error}");
        }
        for key in ["npm/@types/node", "acme/http", "crates-io/serde_json"] {
            let (org, wire) = split(key).unwrap();
            let name = key.split_once('/').unwrap().1;
            assert_eq!(version(org, name).folder_name().unwrap(), folder(&wire));
        }
        assert_eq!(folder("net.http"), "net.http");
    }

    #[test]
    fn every_kind_splits_and_joins() {
        for (key, org, name) in [
            ("acme/http-cli", "acme", "http-cli"),
            ("@acme.net.http_cli", "acme", "net.http_cli"),
            ("com.acme.net.http_cli", "com.acme", "net.http_cli"),
            ("uk.co.acme.net.http", "uk.co.acme", "net.http"),
            ("@com.gitlab.acme.net.http", "@com.gitlab.acme", "net.http"),
            ("npm/left-pad", "npm", "left-pad"),
            ("npm/@types/node", "npm", "z1_QHR5cGVzL25vZGU"),
            ("cran/data.table", "cran", "z1_ZGF0YS50YWJsZQ"),
        ] {
            assert_eq!(split(key), Some((org, name.into())));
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
            ("com.acme.net.http@^1", "com.acme.net.http", Some("^1")),
            ("npm/@types/node", "npm/@types/node", None),
            ("npm/@types/node@^22", "npm/@types/node", Some("^22")),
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
            "@com.acme.net.http",
            "com.gitlab.acme.net.http",
            "com.ac_me.net.http",
            "com..net.http",
            "com.acme/http",
            "com.acme/net.http",
            "acme.net.http",
            "@acme.net/x.http",
            "@acme...",
            "@acme.net.",
            "acme/..",
            "acme/a/b",
            "../x",
            "@Acme.net.http",
            "@acme.'n.t'.http",
            "acme/@types/node",
            "npm/../node",
            "npm/z1_QHR5cGVzL25vZGU",
            "npm/foo/bar",
            "maven/guava",
            "pypi/foo_bar",
            "",
        ] {
            assert_eq!(split(key), None, "{key}");
        }
    }
}
