//! Which packages npm would leave out on this computer.
use serde_json::Value;
use std::path::Path;

pub(super) struct Platform {
    os: &'static str,
    cpu: &'static str,
    libc: Option<&'static str>,
}

impl Platform {
    pub(super) fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        };
        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            "powerpc64" => "ppc64",
            "loongarch64" => "loong64",
            other => other,
        };
        // Not the C library of this binary, which may be linked statically.
        let libc = (os == "linux").then(|| {
            let musl = Path::new("/etc/alpine-release").exists()
                || Path::new(&format!("/lib/ld-musl-{}.so.1", std::env::consts::ARCH)).exists();
            if musl { "musl" } else { "glibc" }
        });
        Self { os, cpu, libc }
    }

    pub(super) fn accepts(&self, item: &Value) -> bool {
        listed(item.get("os"), Some(self.os))
            && listed(item.get("cpu"), Some(self.cpu))
            && (self.os != "linux" || listed(item.get("libc"), self.libc))
    }

    pub(super) fn describe(&self) -> String {
        format!("{}-{}", self.os, self.cpu)
    }
}

/// `["linux"]` names what is accepted, and `["!win32"]` what is not.
fn listed(list: Option<&Value>, own: Option<&str>) -> bool {
    let names: Vec<&str> = match list {
        None | Some(Value::Null) => return true,
        Some(Value::String(name)) => vec![name],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        Some(_) => return false,
    };
    let Some(own) = own else { return true };
    if names.is_empty() || names == ["any"] {
        return true;
    }
    let refused = names.iter().any(|name| name.strip_prefix('!') == Some(own));
    let only_refusals = names.iter().all(|name| name.starts_with('!'));
    !refused && (only_refusals || names.contains(&own))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packages_for_other_computers_are_recognized() {
        let linux = Platform {
            os: "linux",
            cpu: "x64",
            libc: Some("glibc"),
        };
        for (item, accepted) in [
            (json!({}), true),
            (json!({"os": ["linux"], "cpu": ["x64", "arm64"]}), true),
            (json!({"os": ["darwin"]}), false),
            (json!({"os": ["!win32"]}), true),
            (json!({"os": ["!linux"]}), false),
            (json!({"cpu": "arm64"}), false),
            (json!({"os": ["linux"], "libc": ["musl"]}), false),
        ] {
            assert_eq!(linux.accepts(&item), accepted, "{item}");
        }
    }
}
