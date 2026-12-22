//! The operator's programs: hooks, the password command and outside-in checks. They start in the
//! flake's folder, wherever belay was started, and find on PATH first this belay (so `belay exec`
//! in a hook is the program that opened its session), then the settings' `runtimeInputs`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};

/// Where the operator's programs start and what they find on PATH. The default changes neither.
#[derive(Debug, Clone, Default)]
pub struct Programs {
    folder: Option<PathBuf>,
    path: Option<OsString>,
}

impl Programs {
    pub fn new(folder: Option<PathBuf>, runtime_inputs: &[String]) -> Result<Programs> {
        let own = std::env::current_exe()
            .map_err(|source| Error::failed("cannot find belay's own path").with_source(source))?;
        let path = search_path(own.parent(), runtime_inputs, std::env::var_os("PATH"))?;
        Ok(Programs {
            folder,
            path: Some(path),
        })
    }

    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        if let Some(folder) = &self.folder {
            command.current_dir(folder);
        }
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }
}

/// belay's own folder, then the runtime inputs, then the caller's PATH.
fn search_path(
    own: Option<&Path>,
    runtime_inputs: &[String],
    inherited: Option<OsString>,
) -> Result<OsString> {
    let inherited = inherited.unwrap_or_default();
    let folders = own
        .map(Path::to_path_buf)
        .into_iter()
        .chain(runtime_inputs.iter().map(PathBuf::from))
        .chain(std::env::split_paths(&inherited).filter(|path| !path.as_os_str().is_empty()));
    std::env::join_paths(folders).map_err(|source| {
        Error::failed("cannot put the settings' runtimeInputs on PATH").with_source(source)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_folder_then_runtime_inputs_then_the_callers_path() {
        let path = search_path(
            Some(Path::new("/belay/bin")),
            &["/tools/bin".to_string()],
            Some("/usr/bin:/bin".into()),
        );
        assert_eq!(path.unwrap(), "/belay/bin:/tools/bin:/usr/bin:/bin");
    }
}
