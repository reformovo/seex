use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml::Table;

use crate::storage::bootstrap::NativeStorageConfig;

const CONFIG_SCHEMA_VERSION: i64 = 1;

struct ConfigDocument {
    table: Table,
    base_path: PathBuf,
}

struct ConfigLayers {
    global: Option<ConfigDocument>,
    project: Option<ConfigDocument>,
}

impl ConfigLayers {
    fn resolve(
        &self,
        root: &Path,
        backend: Option<&str>,
        catalog: Option<PathBuf>,
        data: Option<PathBuf>,
    ) -> Result<NativeStorageConfig, InitConfigError> {
        self.validate_backend(backend)?;
        Ok(NativeStorageConfig::new(
            root,
            self.path("catalog_path", catalog)?,
            self.path("data_path", data)?,
        ))
    }

    fn setting(&self, key: &str) -> Result<Option<(&str, &Path)>, InitConfigError> {
        for document in [self.project.as_ref(), self.global.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(value) = document.table.get(key) {
                let value = value
                    .as_str()
                    .ok_or_else(|| invalid(format!("config.toml {key} must be a string")))?;
                return Ok(Some((value, &document.base_path)));
            }
        }
        Ok(None)
    }

    fn path(
        &self,
        key: &str,
        explicit: Option<PathBuf>,
    ) -> Result<Option<PathBuf>, InitConfigError> {
        if let Some(path) = explicit {
            require_local_path(key, &path)?;
            return Ok(Some(path));
        }
        let Some((value, base)) = self.setting(key)? else {
            return Ok(None);
        };
        require_local_path(key, Path::new(value))?;
        Ok(Some(base.join(value)))
    }

    fn validate_backend(&self, explicit: Option<&str>) -> Result<(), InitConfigError> {
        let name = match explicit {
            Some(backend) => backend,
            None => self
                .setting("catalog_backend")?
                .map_or("sqlite", |(value, _)| value),
        };
        match name {
            "sqlite" => Ok(()),
            "duckdb" => Err(invalid(
                "catalog_backend must be 'sqlite'; other catalog backends are not supported",
            )),
            _ => Err(invalid(format!("unsupported catalog_backend: {name}"))),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InitConfigError {
    #[error("failed to read {scope} config.toml: {source}")]
    ReadConfig {
        scope: &'static str,
        #[source]
        source: io::Error,
    },

    #[error("invalid {scope} config.toml: {source}")]
    ParseConfig {
        scope: &'static str,
        #[source]
        source: toml::de::Error,
    },

    #[error("{0}")]
    Invalid(String),
}

fn require_local_path(key: &str, path: &Path) -> Result<(), InitConfigError> {
    let path = path.to_string_lossy();
    // pathlib can collapse "s3://bucket" to "s3:/bucket". Keep drive letters local.
    let normalized_uri = path.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.len() > 1 && !scheme.contains(['/', '\\']) && rest.starts_with(['/', '\\'])
    });
    if path.contains("://") || normalized_uri {
        return Err(invalid(format!("{key} must be a local filesystem path")));
    }
    Ok(())
}

/// Explicit builder options win over project and global settings, per key.
pub fn resolve_storage_config(
    root_path: &Path,
    catalog_backend: Option<&str>,
    catalog_path: Option<PathBuf>,
    data_path: Option<PathBuf>,
) -> Result<NativeStorageConfig, InitConfigError> {
    require_local_path("root_path", root_path)?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    load_config_layers_from(root_path, home.as_deref())?.resolve(
        root_path,
        catalog_backend,
        catalog_path,
        data_path,
    )
}

/// A named source without a project config must not fall back to another store.
pub(crate) fn resolve_source_config(root: &Path) -> Result<NativeStorageConfig, InitConfigError> {
    require_local_path("root_path", root)?;
    let Some(project) = load_project_config(root)? else {
        return Ok(NativeStorageConfig::new(root, None, None));
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    ConfigLayers {
        project: Some(project),
        global: load_global_config(home.as_deref())?,
    }
    .resolve(root, None, None, None)
}

fn load_config_layers_from(
    root_path: &Path,
    home_path: Option<&Path>,
) -> Result<ConfigLayers, InitConfigError> {
    Ok(ConfigLayers {
        global: load_global_config(home_path)?,
        project: load_project_config(root_path)?,
    })
}

fn load_global_config(home_path: Option<&Path>) -> Result<Option<ConfigDocument>, InitConfigError> {
    home_path
        .map(|home| load_config_document("global", &home.join(".seex/config.toml"), home))
        .transpose()
        .map(Option::flatten)
}

fn load_project_config(root: &Path) -> Result<Option<ConfigDocument>, InitConfigError> {
    load_config_document("project", &root.join(".seex/config.toml"), root)
}

fn load_config_document(
    scope: &'static str,
    config_path: &Path,
    base_path: &Path,
) -> Result<Option<ConfigDocument>, InitConfigError> {
    let content = match fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(InitConfigError::ReadConfig { scope, source }),
    };
    let table = content
        .parse::<Table>()
        .map_err(|source| InitConfigError::ParseConfig { scope, source })?;
    match table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
    {
        Some(CONFIG_SCHEMA_VERSION) => Ok(Some(ConfigDocument {
            table,
            base_path: base_path.to_owned(),
        })),
        _ => Err(invalid(format!(
            "{scope} config.toml schema_version must be {CONFIG_SCHEMA_VERSION}"
        ))),
    }
}

fn invalid(message: impl Into<String>) -> InitConfigError {
    InitConfigError::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_config(raw: &str) -> ConfigLayers {
        ConfigLayers {
            project: Some(ConfigDocument {
                table: raw.parse().unwrap(),
                base_path: PathBuf::from("project"),
            }),
            global: None,
        }
    }

    fn test_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("seex-{name}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn schema_v1_layers_keep_precedence_and_path_bases() -> Result<(), Box<dyn std::error::Error>> {
        let base = test_directory("config-layers");
        let home = base.join("home");
        let root = base.join("project");
        fs::create_dir_all(home.join(".seex"))?;
        fs::create_dir_all(root.join(".seex"))?;
        fs::write(
            home.join(".seex/config.toml"),
            include_str!("../../tests/fixtures/config/v1-global.toml"),
        )?;
        fs::write(
            root.join(".seex/config.toml"),
            include_str!("../../tests/fixtures/config/v1-project.toml"),
        )?;

        let layers = load_config_layers_from(&root, Some(&home))?;
        layers.validate_backend(None)?;
        assert_eq!(
            layers.path("data_path", None)?,
            Some(root.join(".seex/data"))
        );
        let global_only = ConfigLayers {
            global: layers.global,
            project: None,
        };
        assert_eq!(
            global_only.path("catalog_path", None)?,
            Some(home.join(".seex/global-catalog.ducklake"))
        );
        assert!(global_only.validate_backend(None).is_err());
        fs::remove_dir_all(base)?;
        Ok(())
    }

    #[test]
    fn loaded_config_requires_schema_version_one() -> Result<(), Box<dyn std::error::Error>> {
        let root = test_directory("config-version");
        fs::create_dir_all(root.join(".seex"))?;
        fs::write(root.join(".seex/config.toml"), "data_path = 'data'\n")?;

        let error = load_config_layers_from(&root, None)
            .err()
            .ok_or("missing schema version should fail")?;

        assert_eq!(
            error.to_string(),
            "project config.toml schema_version must be 1"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn catalog_config_merges_explicit_values_over_file_values() -> Result<(), InitConfigError> {
        let config = project_config(
            r#"
            catalog_backend = "duckdb"
            catalog_path = "configured/catalog.sqlite"
        "#,
        );
        config.validate_backend(Some("sqlite"))?;
        assert_eq!(
            config.path("catalog_path", Some(PathBuf::from("explicit/catalog.db")))?,
            Some(PathBuf::from("explicit/catalog.db"))
        );
        Ok(())
    }

    #[test]
    fn catalog_config_uses_file_values_or_sqlite_defaults() -> Result<(), InitConfigError> {
        let config = project_config(
            r#"
            catalog_backend = "sqlite"
            catalog_path = "configured/catalog.sqlite"
        "#,
        );
        config.validate_backend(None)?;
        assert_eq!(
            config.path("catalog_path", None)?,
            Some(PathBuf::from("project/configured/catalog.sqlite"))
        );
        project_config("").validate_backend(None)?;
        assert_eq!(
            NativeStorageConfig::new(Path::new("project"), None, None).catalog_path(),
            Path::new("project/.seex/catalog.sqlite")
        );
        Ok(())
    }

    #[test]
    fn catalog_config_rejects_invalid_file_values() {
        let wrong_type = project_config("catalog_backend = 123");
        let unsupported = project_config("catalog_backend = 'postgres'");
        assert_eq!(
            wrong_type.validate_backend(None).unwrap_err().to_string(),
            "config.toml catalog_backend must be a string"
        );
        assert_eq!(
            unsupported.validate_backend(None).unwrap_err().to_string(),
            "unsupported catalog_backend: postgres"
        );
    }

    #[test]
    fn normalized_uris_are_not_local_paths() {
        for path in ["C:/runs", r"C:\runs", "./results/loss", "./my:project/runs"] {
            assert!(require_local_path("root_path", Path::new(path)).is_ok());
        }
        for path in [
            "s3:/bucket/runs",
            r"s3:\bucket\runs",
            "https://example.com/data",
        ] {
            assert!(require_local_path("root_path", Path::new(path)).is_err());
            assert!(resolve_source_config(Path::new(path)).is_err());
        }
    }

    #[test]
    fn init_config_rejects_remote_data_path() {
        let root_path = std::env::temp_dir().join(format!("seex-config-{}", uuid::Uuid::new_v4()));

        let error = resolve_storage_config(
            &root_path,
            Some("sqlite"),
            None,
            Some(PathBuf::from("s3://bucket/seex")),
        )
        .expect_err("remote data paths must be rejected in the local-only store");

        assert_eq!(
            error.to_string(),
            "data_path must be a local filesystem path"
        );
    }
}
