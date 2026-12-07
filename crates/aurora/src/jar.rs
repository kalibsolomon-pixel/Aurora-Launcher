//! Reads the Fabric metadata that decides compatibility from an already verified JAR.

use std::{io::Read, path::Path};

use serde::Deserialize;

use crate::{Error, invalid};

const MAX_ENTRIES: usize = 4096;
const MAX_METADATA_BYTES: u64 = 256 * 1024;
const MAX_MIXIN_CONFIGS: usize = 64;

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
    let file = std::fs::File::open(path)?;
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
        depends: dependencies(metadata.depends)?,
        breaks: dependencies(metadata.breaks)?,
        mixin_java_majors,
    })
}

fn read_entry(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<String, Error> {
    let entry = archive.by_name(name).map_err(|_| invalid(format!("The JAR has no {name}")))?;
    if entry.size() > MAX_METADATA_BYTES {
        return Err(invalid(format!("The JAR's {name} is too large")));
    }
    let mut text = String::new();
    entry
        .take(MAX_METADATA_BYTES)
        .read_to_string(&mut text)
        .map_err(|_| invalid(format!("The JAR's {name} is unreadable")))?;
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
}
