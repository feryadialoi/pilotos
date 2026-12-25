//! Saved jobs: scripts an agent worked out once, to run again without it. Each is a file the user
//! can read and change, `~/.config/pilotos/jobs/<name>.js`, whose first line says what it does.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

const MAX_NAME: usize = 50;

pub struct Jobs(PathBuf);

#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub about: String,
}

impl Jobs {
    /// The user's jobs.
    pub fn open() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        Self(home.join(".config/pilotos/jobs"))
    }

    /// The file of a job. A name cannot lead out of the folder.
    pub fn path(&self, name: &str) -> Result<PathBuf, String> {
        let fits = !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if fits {
            Ok(self.0.join(format!("{name}.js")))
        } else {
            Err(format!(
                "{name:?} cannot be a job's name. Use small letters, digits and dashes, such as \
                 shopping-list."
            ))
        }
    }

    pub fn exists(&self, name: &str) -> Result<bool, String> {
        Ok(self.path(name)?.exists())
    }

    pub fn save(&self, name: &str, about: &str, code: &str) -> Result<PathBuf, String> {
        let path = self.path(name)?;
        let about = about.split_whitespace().collect::<Vec<_>>().join(" ");
        let write = || {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.0)?;
            // Moved into place whole, so that a job is never half written.
            let new = path.with_extension("js.new");
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&new)?
                .write_all(format!("// {about}\n{}\n", code.trim_end()).as_bytes())?;
            fs::rename(&new, &path)
        };
        write()
            .map(|()| path.clone())
            .map_err(|error| format!("Could not save {}: {error}", path.display()))
    }

    /// The script of a job, in which `args` holds `words`.
    pub fn script(&self, name: &str, words: &[String]) -> Result<String, String> {
        let path = self.path(name)?;
        let code = fs::read_to_string(&path).map_err(|error| match error.kind() {
            ErrorKind::NotFound => format!("There is no job {name:?}. {}", self.summary()),
            _ => format!("Could not read {}: {error}", path.display()),
        })?;
        // On the first line, so that errors name the lines of the file.
        Ok(format!("const args = {};{code}", serde_json::json!(words)))
    }

    /// All jobs, by name.
    pub fn list(&self) -> Vec<Job> {
        let files = fs::read_dir(&self.0).into_iter().flatten().flatten();
        let mut jobs: Vec<_> = files
            .filter_map(|file| {
                let name = file.file_name().to_str()?.strip_suffix(".js")?.to_owned();
                let code = fs::read_to_string(self.path(&name).ok()?).ok()?;
                let about = code.lines().next()?.strip_prefix("//").unwrap_or_default();
                Some(Job {
                    name,
                    about: about.trim().to_owned(),
                })
            })
            .collect();
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        jobs
    }

    /// The jobs as text, one per line.
    pub fn summary(&self) -> String {
        let jobs = self.list();
        if jobs.is_empty() {
            return "No jobs are saved yet. Ask your agent to do something and to save it as a job."
                .into();
        }
        let width = jobs.iter().map(|job| job.name.len()).max().unwrap_or(0);
        let lines: Vec<_> = jobs
            .iter()
            .map(|job| format!("{:width$}  {}", job.name, job.about))
            .collect();
        format!("Saved jobs:\n{}", lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Folder(Jobs);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("pilotos-jobs-{}-{name}", std::process::id());
            Self(Jobs(std::env::temp_dir().join(name)))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.0);
        }
    }

    // spec: pilotos.R-018
    #[test]
    fn a_saved_job_comes_back_with_its_words() {
        let folder = Folder::new("back");
        let jobs = &folder.0;
        let path = jobs
            .save(
                "shopping-list",
                "Makes a list\nin TextEdit",
                "return args[0];",
            )
            .unwrap();
        assert_eq!(
            jobs.list(),
            [Job {
                name: "shopping-list".into(),
                about: "Makes a list in TextEdit".into()
            }]
        );
        let script = jobs.script("shopping-list", &["mi\"lk".into()]).unwrap();
        let outcome = crate::codemode::run(&script, || false, &mut |_, _| Err("none".into()));
        assert_eq!(outcome.result, Some(serde_json::json!("mi\"lk")));
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // spec: pilotos.R-018
    #[test]
    fn a_name_cannot_lead_out_of_the_folder() {
        let folder = Folder::new("out");
        for name in ["", "../x", "a/b", "a.b", "-x", "Aa", "ä", &"a".repeat(51)] {
            assert!(folder.0.save(name, "", "").is_err(), "{name:?}");
            assert!(folder.0.script(name, &[]).is_err(), "{name:?}");
        }
    }

    #[test]
    fn an_unknown_job_names_the_ones_there_are() {
        let folder = Folder::new("unknown");
        let jobs = &folder.0;
        assert!(jobs.script("x", &[]).unwrap_err().contains("No jobs"));
        jobs.save("hello", "Says hello", "").unwrap();
        let error = jobs.script("x", &[]).unwrap_err();
        assert!(error.contains("hello  Says hello"), "{error}");
    }
}
