//! Which versions a requirement allows, for a package of any registry.
//!
//! Zed's own packages have the scheme they declare. A package of another
//! registry, such as `nuget/serilog`, follows the rules of that registry.

use std::collections::BTreeSet;
use std::sync::Mutex;

use zed_interfaces::other_registry::OTHER_REGISTRIES;
use zed_interfaces::other_version::{
    compare_other_registry_versions, newest_other_registry_version, other_registry_requirement_for,
    other_registry_requirement_matches,
};
use zed_interfaces::version::{self, Requirement, VersionScheme};

fn other_registry(package: &str) -> Option<&str> {
    let (registry, _) = package.split_once('/')?;
    OTHER_REGISTRIES.contains(&registry).then_some(registry)
}

pub(crate) fn requirement_matches(
    package: &str,
    scheme: VersionScheme,
    requirement: &str,
    published: &str,
) -> bool {
    match other_registry(package) {
        Some(registry) => other_registry_requirement_matches(registry, requirement, published),
        None => zed_lib::requirement_matches(scheme, requirement, published),
    }
}

/// Like [`requirement_matches`] where the scheme is not known: a requirement
/// that is no range is an exact version.
pub(crate) fn satisfies(package: &str, requirement: &str, published: &str) -> bool {
    match other_registry(package) {
        Some(registry) => other_registry_requirement_matches(registry, requirement, published),
        None => Requirement::parse(requirement).matches(published),
    }
}

/// Newest first.
pub(crate) fn sort_desc(package: &str, versions: &mut [String]) {
    match other_registry(package) {
        Some(registry) => {
            versions.sort_by(|left, right| compare_other_registry_versions(registry, right, left));
        }
        None => version::sort_desc(versions),
    }
}

/// The newest version that the requirement allows.
pub(crate) fn resolve<'a>(
    package: &str,
    requirement: &str,
    versions: &'a [String],
) -> Option<&'a str> {
    match other_registry(package) {
        Some(registry) => newest_other_registry_version(registry, requirement, versions),
        None => version::resolve(&Requirement::parse(requirement), versions),
    }
}

/// What to write down for a package that was asked for without a version: a
/// range from the latest one, or that version itself if it has no order.
pub(crate) fn requirement_for_latest(package: &str, latest: &str) -> String {
    match other_registry(package) {
        Some(registry) => other_registry_requirement_for(registry, latest),
        None if version::parse_version(latest).is_some() => format!("^{latest}"),
        None => latest.to_string(),
    }
}

/// Why nothing can be installed when every allowed version is yanked. An owner
/// yanks or unlists a version to withdraw it.
pub(crate) fn withdrawn(package: &str, versions: &[String], latest: Option<&str>) -> String {
    let shown = versions.iter().take(5).cloned().collect::<Vec<_>>();
    let more = match versions.len() - shown.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let newest = latest
        .filter(|latest| !versions.iter().any(|version| version == latest))
        .map(|latest| format!("; the newest version you can install is {latest}"))
        .unwrap_or_default();
    format!(
        "the owner of {package} withdrew every version that the requirement allows ({}{more}){newest}. A lockfile that already has one keeps working with `zed install --frozen`",
        shown.join(", ")
    )
}

/// Registries whose versions are all meant to be semantic ones.
const SEMANTIC: [&str; 4] = ["crates-io", "jsr", "npm", "terraform"];

/// Published versions that a range can never reach, because they break the
/// rules of their own registry. Only their exact text installs them.
fn unreadable<'a>(package: &str, requirement: &str, versions: &'a [String]) -> Vec<&'a str> {
    let semantic = other_registry(package).is_some_and(|registry| SEMANTIC.contains(&registry));
    let range = !requirement.trim_start().starts_with('=')
        && matches!(Requirement::parse(requirement), Requirement::Range(_));
    if !semantic || !range {
        return Vec::new();
    }
    let unread = |version: &&str| version::parse_version(version).is_none();
    versions.iter().map(String::as_str).filter(unread).collect()
}

/// Says once per package which versions a range leaves out unseen.
pub(crate) fn warn_unreadable(package: &str, requirement: &str, versions: &[String]) {
    static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let skipped = unreadable(package, requirement, versions);
    if skipped.is_empty() || !WARNED.lock().unwrap().insert(package.to_string()) {
        return;
    }
    eprintln!(
        "warning: `{requirement}` cannot reach these versions of {package}, because they are not written as semantic versions: {}",
        skipped.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_follows_the_rules_of_its_registry() {
        let versions = ["7.1.5.1", "7.1.5"].map(str::to_string);
        assert_eq!(resolve("nuget/kit", "^7.1", &versions), Some("7.1.5.1"));
        assert_eq!(resolve("@acme.net.kit", "^7.1", &versions), Some("7.1.5"));
        assert!(satisfies("maven/a:b", ">=20", "33.8.0-jre"));
        assert!(!satisfies("acme/nuget", ">=20", "33.8.0-jre"));
        assert_eq!(requirement_for_latest("maven/a:b", "r09"), "r09");
        assert_eq!(requirement_for_latest("acme/kit", "1.2.0"), "^1.2.0");
        assert_eq!(requirement_for_latest("acme/kit", "legacy"), "legacy");

        let mut versions = ["7.1.5", "7.1.5.1", "7.1.10"].map(str::to_string);
        sort_desc("nuget/kit", &mut versions);
        assert_eq!(versions, ["7.1.10", "7.1.5.1", "7.1.5"]);
    }

    #[test]
    fn a_range_names_the_versions_it_cannot_read() {
        let versions = ["3.0.0", "3.5.0PR1"].map(str::to_string);
        assert_eq!(unreadable("npm/yui", "^3", &versions), ["3.5.0PR1"]);
        for (package, requirement) in [
            ("npm/yui", "=3.0.0"),
            ("npm/yui", "3.5.0PR1"),
            ("maven/a:b", "^3"),
            ("acme/yui", "^3"),
        ] {
            assert!(unreadable(package, requirement, &versions).is_empty());
        }
    }
}
