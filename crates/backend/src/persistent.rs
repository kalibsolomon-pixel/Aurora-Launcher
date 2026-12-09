use std::{path::Path, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::fs::IoOrSerializationError;

#[derive(Debug)]
pub struct Persistent<T: Serialize + for <'de> Deserialize<'de>> {
    path: Arc<Path>,
    dirty: bool,
    data: T
}

impl<T: Serialize + for <'de> Deserialize<'de> + Default> Persistent<T> {
    pub fn load(path: Arc<Path>) -> Self {
        let data = if path.exists() {
            match crate::fs::read_json(&path) {
                Ok(data) => data,
                Err(err) => {
                    log::error!("Error while loading file: {err:?}");
                    T::default()
                },
            }
        } else {
            T::default()
        };
        Self {
            path,
            dirty: false,
            data,
        }
    }
}

impl<T: Serialize + for <'de> Deserialize<'de>> Persistent<T> {
    pub fn try_load(path: Arc<Path>) -> Result<Self, IoOrSerializationError> {
        let data = crate::fs::read_json(&path)?;
        Ok(Self {
            path,
            dirty: false,
            data,
        })
    }

    pub fn load_or(path: Arc<Path>, default_value: T) -> Self {
        let data = crate::fs::read_json(&path).unwrap_or(default_value);
        Self {
            path,
            dirty: false,
            data,
        }
    }

    pub fn modify(&mut self, func: impl FnOnce(&mut T)) {
        if let Err(err) = self.modify_reported(func) {
            log::error!("Failed to save {}: {err:?}", self.path.display());
        }
    }

    /// Applies `func` to the in-memory data and writes it safely to disk, returning any I/O or serialization error.
    pub fn modify_reported(&mut self, func: impl FnOnce(&mut T)) -> Result<(), IoOrSerializationError> {
        if self.dirty {
            self.load_from_disk();
        }

        (func)(&mut self.data);

        let bytes = serde_json::to_vec(&self.data)?;
        crate::fs::write_safe(&self.path, &bytes)?;
        self.dirty = false;
        Ok(())
    }

    pub(crate) fn try_modify(&mut self, func: impl FnOnce(&mut T)) -> Result<(), IoOrSerializationError>
    where
        T: Clone,
    {
        let mut data = self.get().clone();
        func(&mut data);
        crate::fs::write_safe(&self.path, &serde_json::to_vec(&data)?)?;
        self.data = data;
        self.dirty = false;
        Ok(())
    }

    pub fn get(&mut self) -> &T {
        if self.dirty {
            self.load_from_disk();
        }

        &self.data
    }

    /// Reads the already-loaded in-memory data without checking `dirty` (useful right after `load`).
    pub fn get_loaded(&self) -> &T {
        &self.data
    }

    #[inline(always)]
    pub fn sanity_check_path_eq(&self, path: &Path) {
        debug_assert_eq!(path, &*self.path);
    }

    #[inline(always)]
    pub fn mark_changed(&mut self, path: &Path) {
        self.sanity_check_path_eq(path);
        self.dirty = true;
    }

    fn load_from_disk(&mut self) {
        self.dirty = false;

        let Ok(data) = crate::fs::read_json(&self.path) else {
            return;
        };

        self.data = data;
    }
}
