//! Reads the Fabric metadata that decides compatibility from an already verified JAR.

use std::{
    io::{Read, Seek},
    path::Path,
};

use serde::Deserialize;

use crate::{Error, invalid};

const MAX_ENTRIES: usize = 4096;
const MAX_METADATA_BYTES: u64 = 256 * 1024;
const MAX_MIXIN_CONFIGS: usize = 64;
const MAX_NESTED_JARS: usize = 64;
const MAX_NESTED_JAR_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_NESTED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_NESTED_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub mod_id: String,
    /// A Fabric version predicate; alternatives from a metadata array are joined with ` or `.
    pub requirement: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModInfo {
    pub id: String,
    pub version: String,
    pub environment: Option<String>,
    pub provides: Vec<String>,
    pub depends: Vec<Dependency>,
    pub breaks: Vec<Dependency>,
    /// Java major versions required by the mixin configs' `compatibilityLevel`.
    pub mixin_java_majors: Vec<u32>,
}

impl ModInfo {
    pub fn requirement(&self, mod_id: &str) -> Option<&str> {
        self.depends
            .iter()
            .find(|dependency| dependency.mod_id == mod_id)
            .map(|dependency| dependency.requirement.as_str())
    }
}

#[derive(Deserialize)]
struct FabricModJson {
    id: String,
    version: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    depends: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    breaks: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    mixins: Vec<MixinEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MixinEntry {
    Config(String),
    WithEnvironment { config: String },
}

#[derive(Deserialize)]
struct MixinConfig {
    #[serde(rename = "compatibilityLevel")]
    compatibility_level: Option<String>,
}

pub fn inspect(path: &Path) -> Result<ModInfo, Error> {
    let file = std::io::BufReader::with_capacity(64 * 1024, std::fs::File::open(path)?);
    let mut archive = zip::ZipArchive::new(file).map_err(|_| invalid("The JAR is not a valid archive"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid("The JAR has too many entries"));
    }

    let metadata: FabricModJson = parse_json(&read_entry(&mut archive, "fabric.mod.json")?)
        .map_err(|_| invalid("The JAR's fabric.mod.json is malformed"))?;
    if metadata.mixins.len() > MAX_MIXIN_CONFIGS {
        return Err(invalid("The JAR declares too many mixin configs"));
    }

    let mut mixin_java_majors = Vec::new();
    for entry in &metadata.mixins {
        let (MixinEntry::Config(name) | MixinEntry::WithEnvironment { config: name }) = entry;
        let config: MixinConfig = parse_json(&read_entry(&mut archive, name)?)
            .map_err(|_| invalid(format!("The JAR's mixin config {name} is malformed")))?;
        if let Some(level) = config.compatibility_level {
            let major = level
                .strip_prefix("JAVA_")
                .and_then(|major| major.parse::<u32>().ok())
                .filter(|major| (6..=99).contains(major))
                .ok_or_else(|| invalid(format!("The mixin config {name} has an unknown compatibility level")))?;
            mixin_java_majors.push(major);
        }
    }

    Ok(ModInfo {
        id: metadata.id,
        version: metadata.version,
        environment: metadata.environment,
        provides: metadata.provides,
        depends: dependencies(metadata.depends)?,
        breaks: dependencies(metadata.breaks)?,
        mixin_java_majors,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedModInfo {
    pub id: String,
    pub version: String,
    pub provides: Vec<String>,
    pub breaks: Vec<Dependency>,
}

/// Fabric metadata read from an installed mod JAR in `mods/` for conflict and dependency checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledModInfo {
    pub id: String,
    pub version: String,
    pub name: Option<String>,
    pub environment: Option<String>,
    pub provides: Vec<String>,
    pub breaks: Vec<Dependency>,
    pub nested: Vec<NestedModInfo>,
}

impl InstalledModInfo {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or(&self.id)
    }

    /// Returns the version of `mod_id` provided by this JAR (top-level `id`, `provides`, or a nested Jar-in-Jar).
    pub fn provides_mod(&self, mod_id: &str) -> Option<&str> {
        if self.id == mod_id || self.provides.iter().any(|provided| provided == mod_id) {
            return Some(&self.version);
        }
        self.nested.iter().find_map(|nested| {
            (nested.id == mod_id || nested.provides.iter().any(|provided| provided == mod_id))
                .then_some(nested.version.as_str())
        })
    }

    /// Every Fabric mod id declared by this JAR (top-level, `provides`, and nested Jar-in-Jar entries).
    pub fn all_mod_ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str()).chain(self.provides.iter().map(String::as_str)).chain(
            self.nested.iter().flat_map(|nested| {
                std::iter::once(nested.id.as_str()).chain(nested.provides.iter().map(String::as_str))
            }),
        )
    }
}

#[derive(Deserialize)]
struct NestedJarEntry {
    file: String,
}

#[derive(Deserialize)]
struct InstalledFabricModJson {
    id: String,
    version: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    breaks: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    jars: Vec<NestedJarEntry>,
}

/// Reads Fabric metadata from an arbitrary installed mod JAR without rejecting missing mixin configs.
/// Returns `None` for non-Fabric archives or unreadable files so user folders can be scanned safely.
pub fn inspect_installed(path: &Path) -> Option<InstalledModInfo> {
    let file = std::io::BufReader::with_capacity(64 * 1024, std::fs::File::open(path).ok()?);
    let mut archive = zip::ZipArchive::new(file).ok()?;
    if archive.len() > MAX_ENTRIES {
        return None;
    }
    let metadata: InstalledFabricModJson = parse_json(&read_entry(&mut archive, "fabric.mod.json").ok()?).ok()?;
    let breaks = dependencies_lossy(metadata.breaks);

    let mut nested = Vec::new();
    if metadata.environment.as_deref() != Some("server") {
        let mut budget = NestedBudget {
            jars: MAX_NESTED_JARS,
            bytes: MAX_TOTAL_NESTED_BYTES,
        };
        read_nested_jars(&mut archive, metadata.jars, &mut nested, &mut budget, 0);
    }

    Some(InstalledModInfo {
        id: metadata.id,
        version: metadata.version,
        name: metadata.name,
        environment: metadata.environment,
        provides: metadata.provides,
        breaks,
        nested,
    })
}

struct NestedBudget {
    jars: usize,
    bytes: u64,
}

fn read_nested_jars(
    archive: &mut zip::ZipArchive<impl Read + Seek>,
    declarations: Vec<NestedJarEntry>,
    nested: &mut Vec<NestedModInfo>,
    budget: &mut NestedBudget,
    depth: usize,
) {
    if depth >= MAX_NESTED_DEPTH {
        return;
    }
    for declaration in declarations {
        if budget.jars == 0 || budget.bytes == 0 {
            break;
        }
        budget.jars -= 1;
        let Ok(entry) = archive.by_name(&declaration.file) else {
            continue;
        };
        let size = entry.size();
        if size == 0 || size > budget.bytes || size > MAX_NESTED_JAR_BYTES || !entry.is_file() {
            continue;
        }
        budget.bytes -= size;
        let mut bytes = Vec::new();
        if entry.take(size + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 != size {
            continue;
        }
        let Ok(mut inner) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
            continue;
        };
        if inner.len() > MAX_ENTRIES {
            continue;
        }
        let Some(metadata) = read_entry(&mut inner, "fabric.mod.json")
            .ok()
            .and_then(|text| parse_json::<InstalledFabricModJson>(&text).ok())
        else {
            continue;
        };
        if metadata.environment.as_deref() == Some("server") {
            continue;
        }
        nested.push(NestedModInfo {
            id: metadata.id,
            version: metadata.version,
            provides: metadata.provides,
            breaks: dependencies_lossy(metadata.breaks),
        });
        read_nested_jars(&mut inner, metadata.jars, nested, budget, depth + 1);
    }
}

fn dependencies_lossy(map: serde_json::Map<String, serde_json::Value>) -> Vec<Dependency> {
    map.into_iter()
        .filter_map(|(mod_id, value)| {
            let requirement = match value {
                serde_json::Value::String(requirement) => requirement,
                serde_json::Value::Array(alternatives) => alternatives
                    .into_iter()
                    .filter_map(|alternative| match alternative {
                        serde_json::Value::String(requirement) => Some(requirement),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" or "),
                _ => return None,
            };
            (!requirement.is_empty()).then_some(Dependency { mod_id, requirement })
        })
        .collect()
}

fn read_entry(archive: &mut zip::ZipArchive<impl Read + Seek>, name: &str) -> Result<String, Error> {
    let entry = archive.by_name(name).map_err(|_| invalid(format!("The JAR has no {name}")))?;
    if entry.size() > MAX_METADATA_BYTES {
        return Err(invalid(format!("The JAR's {name} is too large")));
    }
    let size = entry.size();
    let mut text = String::new();
    entry
        .take(size + 1)
        .read_to_string(&mut text)
        .map_err(|_| invalid(format!("The JAR's {name} is unreadable")))?;
    if text.len() as u64 != size {
        return Err(invalid(format!("The JAR's {name} does not match its ZIP size")));
    }
    Ok(text)
}

/// Fabric Loader tolerates raw line breaks and tabs inside strings, so they are treated as whitespace.
fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    serde_json::from_str(&text.replace(['\r', '\n', '\t'], " "))
}

fn dependencies(map: serde_json::Map<String, serde_json::Value>) -> Result<Vec<Dependency>, Error> {
    map.into_iter()
        .map(|(mod_id, value)| {
            let requirement = match value {
                serde_json::Value::String(requirement) => requirement,
                serde_json::Value::Array(alternatives) => alternatives
                    .into_iter()
                    .map(|alternative| match alternative {
                        serde_json::Value::String(requirement) => Ok(requirement),
                        _ => Err(invalid(format!("The dependency on {mod_id} is malformed"))),
                    })
                    .collect::<Result<Vec<_>, _>>()?
                    .join(" or "),
                _ => return Err(invalid(format!("The dependency on {mod_id} is malformed"))),
            };
            Ok(Dependency { mod_id, requirement })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    /// Builds a JAR containing the given entries.
    pub(crate) fn jar_bytes(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, contents) in entries {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(contents.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    pub(crate) fn client_jar(version: &str, minecraft: &str) -> Vec<u8> {
        let fabric = format!(
            r#"{{"schemaVersion":1,"id":"aurora","version":"{version}","environment":"client",
            "depends":{{"fabricloader":">=0.16.0","minecraft":"~{minecraft}","java":">=25","fabric-api":"*"}},
            "breaks":{{"betterhitreg":"*"}},"mixins":["aurora.mixins.json"]}}"#
        );
        jar_bytes(&[
            ("fabric.mod.json", &fabric),
            ("aurora.mixins.json", r#"{"compatibilityLevel":"JAVA_25"}"#),
        ])
    }

    /// Writes `bytes` to `name` in a folder of its own, so tests running in parallel never share a file.
    pub(crate) fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let call = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("aurora-crate-test-{}-{call}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    pub(crate) fn remove_temp(path: &std::path::Path) {
        std::fs::remove_file(path).unwrap();
        _ = std::fs::remove_dir(path.parent().unwrap());
    }

    #[test]
    fn reads_fabric_metadata_and_mixin_java() {
        let path = write_temp("inspect-client.jar", &client_jar("3.10.0", "26.3"));
        let info = inspect(&path).unwrap();
        remove_temp(&path);
        assert_eq!(info.id, "aurora");
        assert_eq!(info.version, "3.10.0");
        assert_eq!(info.environment.as_deref(), Some("client"));
        assert_eq!(info.requirement("minecraft"), Some("~26.3"));
        assert_eq!(info.breaks[0].mod_id, "betterhitreg");
        assert_eq!(info.mixin_java_majors, [25]);
    }

    #[test]
    fn joins_alternatives_and_tolerates_raw_line_breaks() {
        let fabric = "{\"id\":\"ephemera\",\"version\":\"1.6.0\",\"depends\":{\"minecraft\":[\"~26.2\",\"~26.3\"]},\n\"mixins\":[{\"config\":\"a.json\",\"environment\":\"client\"}]}";
        let path = write_temp("inspect-alternatives.jar", &jar_bytes(&[("fabric.mod.json", fabric), ("a.json", "{}")]));
        let info = inspect(&path).unwrap();
        remove_temp(&path);
        assert_eq!(info.requirement("minecraft"), Some("~26.2 or ~26.3"));
        assert!(info.mixin_java_majors.is_empty());
    }

    #[test]
    fn rejects_missing_or_malformed_metadata() {
        for (name, entries) in [
            ("no-metadata.jar", vec![("other.txt", "x")]),
            ("bad-json.jar", vec![("fabric.mod.json", "{")]),
            (
                "missing-mixin.jar",
                vec![("fabric.mod.json", r#"{"id":"a","version":"1","mixins":["m.json"]}"#)],
            ),
            (
                "bad-level.jar",
                vec![
                    ("fabric.mod.json", r#"{"id":"a","version":"1","mixins":["m.json"]}"#),
                    ("m.json", r#"{"compatibilityLevel":"JAVA_X"}"#),
                ],
            ),
            (
                "bad-dependency.jar",
                vec![("fabric.mod.json", r#"{"id":"a","version":"1","depends":{"minecraft":5}}"#)],
            ),
        ] {
            let path = write_temp(name, &jar_bytes(&entries));
            assert!(inspect(&path).is_err(), "{name}");
            remove_temp(&path);
        }
    }

    #[test]
    fn inspects_installed_mod_with_provides_breaks_and_nested_jars() {
        let nested_bytes =
            jar_bytes(&[("fabric.mod.json", r#"{"id":"sodium","version":"0.6.13","provides":["indium"]}"#)]);
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        writer
            .write_all(
                br#"{"id":"bundle","version":"1.0.0","name":"Shader Bundle","provides":["iris"],"breaks":{"ephemera":"*"},"jars":[{"file":"META-INF/jars/sodium.jar"}]}"#,
            )
            .unwrap();
        writer
            .start_file("META-INF/jars/sodium.jar", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&nested_bytes).unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let path = write_temp("bundle.jar", &bytes);
        let info = inspect_installed(&path).unwrap();
        remove_temp(&path);

        assert_eq!(info.display_name(), "Shader Bundle");
        assert_eq!(info.provides_mod("bundle"), Some("1.0.0"));
        assert_eq!(info.provides_mod("iris"), Some("1.0.0"));
        assert_eq!(info.provides_mod("sodium"), Some("0.6.13"));
        assert_eq!(info.provides_mod("indium"), Some("0.6.13"));
        assert_eq!(info.provides_mod("nvidium"), None);
        assert_eq!(info.breaks.len(), 1);
        assert_eq!(info.breaks[0].mod_id, "ephemera");
    }
}
