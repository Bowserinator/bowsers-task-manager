//! Desktop folder selection with command-line fallbacks.
use btm_core::{traits::FolderPicker, ActionError};
use std::collections::HashMap;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

pub struct LinuxFolderPicker;

fn uri_path(uri: &str) -> Result<PathBuf, String> {
    let path = uri
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| uri.strip_prefix("file:///").map(|s| format!("/{s}")))
        .ok_or("The picker returned a non-local folder")?;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(&path).collect();
    if bytes.contains(&0) {
        return Err("The picker returned an invalid path".into());
    }
    Ok(std::ffi::OsString::from_vec(bytes).into())
}

fn portal(start: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let conn = Connection::session().map_err(|e| e.to_string())?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .map_err(|e| e.to_string())?;
    if proxy.get_property::<u32>("version").map_err(|e| e.to_string())? < 3 {
        return Err("The folder portal is too old".into());
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let token = format!("btm_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let sender = conn
        .unique_name()
        .ok_or("No session bus name")?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .map_err(|e| e.to_string())?;
    let mut responses = request.receive_signal("Response").map_err(|e| e.to_string())?;
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("directory", Value::from(true));
    options.insert("modal", Value::from(true));
    options.insert("multiple", Value::from(false));
    options.insert("accept_label", Value::from("Scan"));
    if let Some(start) = start {
        let mut bytes = start.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        options.insert("current_folder", Value::from(bytes));
    }
    let _: OwnedObjectPath = proxy
        .call("OpenFile", &("", "Select a folder to scan", options))
        .map_err(|e| e.to_string())?;
    let response = responses.next().ok_or("The folder portal disconnected")?;
    let (code, mut results): (u32, HashMap<String, OwnedValue>) =
        response.body().deserialize().map_err(|e| e.to_string())?;
    match code {
        0 => {
            let uris: Vec<String> = results
                .remove("uris")
                .ok_or("No folder returned")?
                .try_into()
                .map_err(|e: zbus::zvariant::Error| e.to_string())?;
            uri_path(uris.first().ok_or("No folder returned")?).map(Some)
        }
        1 => Ok(None),
        _ => Err("The folder portal failed".into()),
    }
}

/// Runs only the desktop-user portion; used by the hidden picker subprocess.
pub fn pick_local(start: Option<&Path>) -> Result<Option<PathBuf>, ActionError> {
    if let Ok(result) = portal(start) {
        return Ok(result);
    }
    for name in ["zenity", "kdialog", "yad", "qarma"] {
        let mut cmd = Command::new(name);
        match name {
            "kdialog" => {
                cmd.arg("--getexistingdirectory").arg(start.unwrap_or(Path::new("/")));
            }
            "yad" => {
                cmd.args(["--file", "--directory", "--title=Select a folder to scan"]);
            }
            _ => {
                cmd.args(["--file-selection", "--directory", "--title=Select a folder to scan"]);
            }
        }
        let Ok(output) = cmd.output() else {
            continue;
        };
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        if output.status.success() {
            let mut bytes = output.stdout;
            if bytes.last() == Some(&b'\n') {
                bytes.pop();
            }
            if !bytes.is_empty() {
                return Ok(Some(std::ffi::OsString::from_vec(bytes).into()));
            }
        }
    }
    Err(ActionError::new(
        "Select folder",
        None,
        None,
        "No desktop folder picker is available. Enter a folder path instead.",
    ))
}

impl FolderPicker for LinuxFolderPicker {
    fn pick_folder(&self, start: Option<&Path>) -> Result<Option<PathBuf>, ActionError> {
        if let Some(user) = crate::launcher::desktop_user() {
            let exe = std::env::current_exe().map_err(|e| {
                ActionError::new("Select folder", e.raw_os_error(), None, e.to_string())
            })?;
            let output = Command::new("runuser")
                .args(["-u", user.name.as_str(), "--", "env"])
                .args(user.session_env().into_iter().map(|(k, v)| format!("{k}={v}")))
                .arg(exe)
                .arg("--pick-folder")
                .output()
                .map_err(|e| {
                    ActionError::new("Select folder", e.raw_os_error(), None, e.to_string())
                })?;
            return match output.status.code() {
                Some(0) if !output.stdout.is_empty() => {
                    Ok(Some(std::ffi::OsString::from_vec(output.stdout).into()))
                }
                Some(1) => Ok(None),
                _ => Err(ActionError::new(
                    "Select folder",
                    None,
                    None,
                    "The desktop picker is unavailable. Enter a folder path instead.",
                )),
            };
        }
        pick_local(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_local_uris_losslessly() {
        assert_eq!(uri_path("file:///tmp/a%20b").unwrap(), Path::new("/tmp/a b"));
        assert_eq!(
            uri_path("file://localhost/tmp/%ff").unwrap().as_os_str().as_bytes(),
            b"/tmp/\xff"
        );
        assert!(uri_path("file://remote/path").is_err());
        assert!(uri_path("file:///tmp/%00").is_err());
    }
}
