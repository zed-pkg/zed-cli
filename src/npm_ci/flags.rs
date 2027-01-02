//! Reachability for the dev, optional and peer flags in the npm lock.
use super::tree::{Kind, Packages, edge_start, edges, follow, is_folder, lookup};
use anyhow::{Context, Result};
use serde_json::json;
use std::collections::BTreeSet;

/// Every slot that the project leads to without these kinds of requirement.
fn reached(packages: &Packages, without: &[Kind]) -> Result<BTreeSet<String>> {
    let mut queue: Vec<&str> = packages
        .keys()
        .map(String::as_str)
        .filter(|slot| is_folder(slot))
        .collect();
    let mut seen: BTreeSet<String> = queue.iter().map(|slot| (*slot).to_owned()).collect();
    while let Some(slot) = queue.pop() {
        let requirements = edges(&packages[slot], is_folder(slot)).with_context(|| {
            format!("reading requirements of `{slot}` while computing npm lock flags")
        })?;
        for edge in requirements {
            if without.contains(&edge.kind) {
                continue;
            }
            if let Some((at, item)) = lookup(packages, edge_start(slot, &edge), &edge.name) {
                let (to, _) = follow(packages, at, item)?;
                if seen.insert(to.to_owned()) {
                    queue.push(to);
                }
            }
        }
    }
    Ok(seen)
}

/// Mark packages that only development, optional features or peers need, as npm
/// does, so that `npm ci --omit=dev` leaves out the right ones.
pub(super) fn flag(packages: &mut Packages) -> Result<()> {
    let optional = [Kind::Optional, Kind::OptionalPeer];
    let peer = [Kind::Peer, Kind::OptionalPeer];
    let without_dev = reached(packages, &[Kind::Dev])?;
    let without_optional = reached(packages, &optional)?;
    let without_both = reached(packages, &[Kind::Dev, Kind::Optional, Kind::OptionalPeer])?;
    let without_peer = reached(packages, &peer)?;
    for (slot, item) in packages.iter_mut() {
        let Some(entry) = item.as_object_mut() else {
            continue;
        };
        if is_folder(slot) || entry.contains_key("link") {
            continue;
        }
        let dev = !without_dev.contains(slot);
        let optional = !without_optional.contains(slot);
        let both = !dev && !optional && !without_both.contains(slot);
        for (field, on) in [
            ("dev", dev),
            ("optional", optional),
            ("devOptional", both),
            ("peer", !without_peer.contains(slot)),
        ] {
            if on {
                entry.insert(field.into(), json!(true));
            } else {
                entry.remove(field);
            }
        }
    }
    Ok(())
}
