//! Confirmation prompts shown with the desktop's own dialogs.
use btm_core::traits::SystemConfirm;
use std::process::Command;

pub struct LinuxSystemConfirm;

impl SystemConfirm for LinuxSystemConfirm {
    fn confirm(&self, title: &str, body: &str, ok_text: &str) -> Option<bool> {
        let ok_button = format!("--button={ok_text}:0");
        for name in ["zenity", "kdialog", "yad", "qarma"] {
            let mut cmd = Command::new(name);
            match name {
                "kdialog" => {
                    cmd.args([
                        "--title",
                        title,
                        "--yes-label",
                        ok_text,
                        "--no-label",
                        "Cancel",
                        "--warningyesno",
                        body,
                    ]);
                }
                "yad" => {
                    cmd.args(["--title", title, "--text", body, "--no-markup"])
                        .args(["--button=Cancel:1", ok_button.as_str()]);
                }
                _ => {
                    cmd.args(["--question", "--no-markup", "--title", title, "--text", body])
                        .args(["--ok-label", ok_text, "--cancel-label", "Cancel"]);
                }
            }
            if let Ok(output) = cmd.output() {
                return Some(output.status.success());
            }
        }
        None
    }
}
