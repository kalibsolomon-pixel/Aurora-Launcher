//! Decides whether a verified mod fits an instance's Minecraft, Fabric Loader, Java and Fabric API.

use crate::{jar::ModInfo, versions};

/// The instance a mod is checked against. `None` means the launcher will choose a version that satisfies the mod's
/// requirement (see [`ModInfo::requirement`]), as it does for Fabric Loader when no version is pinned.
#[derive(Clone, Debug)]
pub struct Environment<'a> {
    pub minecraft: &'a str,
    pub java_major: u32,
    pub fabric_loader: Option<&'a str>,
    pub fabric_api: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Incompatibility {
    #[error("it does not run on the client")]
    ServerOnly,
    #[error("it does not declare a {0} requirement")]
    MissingRequirement(&'static str),
    #[error("it needs Minecraft {0}")]
    Minecraft(String),
    #[error("it needs Fabric Loader {0}")]
    FabricLoader(String),
    #[error("it needs Java {0}")]
    Java(String),
    #[error("its mixins need Java {0}")]
    MixinJava(u32),
    #[error("it needs Fabric API {0}")]
    FabricApi(String),
    #[error("it depends on {0}, which Aurora Launcher does not manage")]
    UnknownDependency(String),
    #[error("it breaks {0} {1}")]
    Breaks(String, String),
}

/// Requirements every Aurora product must declare, so compatibility is never assumed.
const REQUIRED: [&str; 3] = ["minecraft", "fabricloader", "java"];

pub fn check(info: &ModInfo, environment: &Environment) -> Result<(), Incompatibility> {
    if info.environment.as_deref() == Some("server") {
        return Err(Incompatibility::ServerOnly);
    }
    if let Some(missing) = REQUIRED.into_iter().find(|id| info.requirement(id).is_none()) {
        return Err(Incompatibility::MissingRequirement(missing));
    }
    let java = environment.java_major.to_string();
    for dependency in &info.depends {
        let requirement = &dependency.requirement;
        // Malformed or unsupported predicates never count as satisfied.
        let fits = |value: &str| versions::satisfies(value, requirement).unwrap_or(false);
        match dependency.mod_id.as_str() {
            "minecraft" if !fits(environment.minecraft) => return Err(Incompatibility::Minecraft(requirement.clone())),
            "java" if !fits(&java) => return Err(Incompatibility::Java(requirement.clone())),
            "fabricloader" if environment.fabric_loader.is_some_and(|loader| !fits(loader)) => {
                return Err(Incompatibility::FabricLoader(requirement.clone()));
            },
            "fabric-api" | "fabric" if environment.fabric_api.is_some_and(|api| !fits(api)) => {
                return Err(Incompatibility::FabricApi(requirement.clone()));
            },
            "minecraft" | "java" | "fabricloader" | "fabric-api" | "fabric" => {},
            other => return Err(Incompatibility::UnknownDependency(other.to_owned())),
        }
    }
    for broken in &info.breaks {
        let requirement = &broken.requirement;
        let builtin = match broken.mod_id.as_str() {
            "minecraft" => Some(environment.minecraft),
            "java" => Some(java.as_str()),
            "fabricloader" => environment.fabric_loader,
            "fabric-api" | "fabric" => environment.fabric_api,
            _ => None,
        };
        if let Some(value) = builtin
            && versions::satisfies(value, requirement) != Ok(false)
        {
            return Err(Incompatibility::Breaks(broken.mod_id.clone(), requirement.clone()));
        }
    }
    if let Some(major) = info.mixin_java_majors.iter().copied().find(|major| *major > environment.java_major) {
        return Err(Incompatibility::MixinJava(major));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jar::Dependency;

    fn info(depends: &[(&str, &str)]) -> ModInfo {
        ModInfo {
            id: "aurora".into(),
            version: "3.10.0".into(),
            environment: Some("client".into()),
            provides: vec![],
            depends: depends
                .iter()
                .map(|(id, req)| Dependency {
                    mod_id: (*id).into(),
                    requirement: (*req).into(),
                })
                .collect(),
            breaks: vec![],
            mixin_java_majors: vec![25],
        }
    }

    const CLIENT: &[(&str, &str)] = &[
        ("fabricloader", ">=0.16.0"),
        ("minecraft", "~26.3"),
        ("java", ">=25"),
        ("fabric-api", "*"),
    ];

    fn env<'a>(minecraft: &'a str, loader: Option<&'a str>, api: Option<&'a str>) -> Environment<'a> {
        Environment {
            minecraft,
            java_major: 25,
            fabric_loader: loader,
            fabric_api: api,
        }
    }

    #[test]
    fn accepts_a_matching_instance() {
        assert_eq!(check(&info(CLIENT), &env("26.3", Some("0.20.1"), Some("0.166.0+26.3"))), Ok(()));
        assert_eq!(check(&info(CLIENT), &env("26.3.1", None, None)), Ok(()));
    }

    #[test]
    fn reports_the_first_unmet_requirement() {
        let client = info(CLIENT);
        assert_eq!(check(&client, &env("26.2", None, None)), Err(Incompatibility::Minecraft("~26.3".into())));
        assert_eq!(
            check(&client, &env("26.3", Some("0.15.11"), None)),
            Err(Incompatibility::FabricLoader(">=0.16.0".into()))
        );
        let mut old_java = env("26.3", None, None);
        old_java.java_major = 21;
        assert_eq!(check(&client, &old_java), Err(Incompatibility::Java(">=25".into())));

        let mut mixins = info(&[("fabricloader", "*"), ("minecraft", "*"), ("java", "*")]);
        mixins.mixin_java_majors = vec![26];
        assert_eq!(check(&mixins, &env("26.3", None, None)), Err(Incompatibility::MixinJava(26)));

        let api = info(&[
            ("fabricloader", "*"),
            ("minecraft", "*"),
            ("java", "*"),
            ("fabric-api", ">=0.170.0"),
        ]);
        assert_eq!(
            check(&api, &env("26.3", None, Some("0.166.0+26.3"))),
            Err(Incompatibility::FabricApi(">=0.170.0".into()))
        );
    }

    #[test]
    fn never_assumes_compatibility() {
        assert_eq!(
            check(&info(&[("minecraft", "*"), ("java", "*")]), &env("26.3", None, None)),
            Err(Incompatibility::MissingRequirement("fabricloader"))
        );
        let unknown = info(&[
            ("fabricloader", "*"),
            ("minecraft", "*"),
            ("java", "*"),
            ("sodium", "*"),
        ]);
        assert_eq!(
            check(&unknown, &env("26.3", None, None)),
            Err(Incompatibility::UnknownDependency("sodium".into()))
        );
        let malformed = info(&[("fabricloader", "*"), ("minecraft", ">=26.x"), ("java", "*")]);
        assert!(matches!(check(&malformed, &env("26.3", None, None)), Err(Incompatibility::Minecraft(_))));
        let mut server = info(CLIENT);
        server.environment = Some("server".into());
        assert_eq!(check(&server, &env("26.3", None, None)), Err(Incompatibility::ServerOnly));

        let mut breaks_mc = info(CLIENT);
        breaks_mc.breaks.push(Dependency {
            mod_id: "minecraft".into(),
            requirement: ">=26.3".into(),
        });
        assert_eq!(
            check(&breaks_mc, &env("26.3", None, None)),
            Err(Incompatibility::Breaks("minecraft".into(), ">=26.3".into()))
        );

        let empty_dep = info(&[("fabricloader", "*"), ("minecraft", ""), ("java", "*")]);
        assert_eq!(
            check(&empty_dep, &env("26.3", None, None)),
            Err(Incompatibility::Minecraft(String::new()))
        );

        let mut empty_breaks = info(CLIENT);
        empty_breaks.breaks.push(Dependency {
            mod_id: "minecraft".into(),
            requirement: String::new(),
        });
        assert_eq!(
            check(&empty_breaks, &env("26.3", None, None)),
            Err(Incompatibility::Breaks("minecraft".into(), String::new()))
        );
    }
}
