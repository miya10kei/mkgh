use std::{env, fs, io::ErrorKind, path::PathBuf};

use anyhow::{Context, Result};

/// 登録したリポジトリを1行に1つずつ書いたファイル
pub struct Registry {
    path: PathBuf,
}

impl Registry {
    pub fn open() -> Result<Self> {
        let config = env::var_os("XDG_CONFIG_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(env::home_dir()?.join(".config")))
            .context("could not find the home directory")?;
        Ok(Self {
            path: config.join("mkgh/repos"),
        })
    }

    pub fn load(&self) -> Result<Vec<String>> {
        let text = match fs::read_to_string(&self.path) {
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            text => text.with_context(|| format!("could not read {}", self.path.display()))?,
        };
        let mut names: Vec<String> = Vec::new();
        for name in text.lines().map(str::trim).filter(|name| is_name(name)) {
            if !names.iter().any(|other| other == name) {
                names.push(name.into());
            }
        }
        Ok(names)
    }

    /// 登録済みなら解除し、なければ登録して、登録後の一覧を返す。
    /// 複数のmkghで同時に登録しても互いに消さないよう、書く直前に読み直す
    pub fn toggle(&self, name: &str) -> Result<Vec<String>> {
        let mut names = self.load()?;
        match names.iter().position(|other| other == name) {
            Some(index) => {
                names.remove(index);
            }
            None => names.push(name.into()),
        }
        let text: String = names.iter().map(|name| format!("{name}\n")).collect();
        let write = || {
            fs::create_dir_all(self.path.parent()?).ok()?;
            fs::write(&self.path, text).ok()
        };
        write().with_context(|| format!("could not write {}", self.path.display()))?;
        Ok(names)
    }
}

/// `owner/name`の形か
pub fn is_name(text: &str) -> bool {
    let is_part = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    text.split_once('/')
        .is_some_and(|(owner, name)| is_part(owner) && is_part(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_adds_and_removes() {
        let directory = env::temp_dir().join(format!("mkgh-test-{}", std::process::id()));
        let registry = Registry {
            path: directory.join("mkgh/repos"),
        };
        assert_eq!(registry.load().unwrap(), [""; 0]);
        registry.toggle("me/a").unwrap();
        registry.toggle("me/b").unwrap();
        assert_eq!(registry.load().unwrap(), ["me/a", "me/b"]);
        assert_eq!(registry.toggle("me/a").unwrap(), ["me/b"]);
        fs::write(&registry.path, "me/b\n# note\n\n me/c \nme/b\n").unwrap();
        assert_eq!(registry.load().unwrap(), ["me/b", "me/c"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn is_name_requires_an_owner_and_a_name() {
        assert!(is_name("me/my-app.rs"));
        for text in ["app", "me/", "/app", "a/b/c", "me/a b"] {
            assert!(!is_name(text), "{text}");
        }
    }
}
