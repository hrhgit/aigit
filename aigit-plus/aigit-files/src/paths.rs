use aigit_plugin_kit::Result;
use aigit_plugin_kit::git;
use serde::Serialize;
use std::borrow::Cow;
use std::path::Path;

pub fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == 0).filter(|p| !p.is_empty())
}

pub fn ls_files(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = git::command(dir);
    cmd.args(["ls-files", "-z"]).args(args);
    Ok(git::output(&mut cmd, None)?
        .checked(|| format!("git -C {} ls-files {}", dir.display(), args.join(" ")))?
        .stdout)
}

pub fn relative_path(raw: &[u8]) -> Option<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(raw)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(raw).ok().map(Path::new)
    }
}

#[derive(Serialize)]
pub struct Label<'a> {
    pub path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_raw: Option<String>,
}

impl<'a> Label<'a> {
    pub fn new(raw: &'a [u8]) -> Self {
        let (path, path_raw) = display(raw);
        Self { path, path_raw }
    }

    pub fn into_owned(self) -> Label<'static> {
        Label {
            path: Cow::Owned(self.path.into_owned()),
            path_raw: self.path_raw,
        }
    }

    pub fn text(&self) -> String {
        match &self.path_raw {
            Some(raw) => format!("{:?}（原始字节 {raw}）", self.path),
            None if self.path.chars().any(char::is_control) => format!("{:?}", self.path),
            None => self.path.to_string(),
        }
    }
}

#[derive(Serialize)]
pub struct Directory<'a> {
    pub dir: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir_raw: Option<String>,
}

impl<'a> Directory<'a> {
    pub fn new(dir: &'a Path) -> Self {
        let (dir, dir_raw) = display(dir.as_os_str().as_encoded_bytes());
        Self { dir, dir_raw }
    }
}

// 和 aigit-readfs 的 *_raw 字段一样，以十六进制保留无法表示成文本的字节。
fn display(raw: &[u8]) -> (Cow<'_, str>, Option<String>) {
    let text = String::from_utf8_lossy(raw);
    let encoded = matches!(text, Cow::Owned(_)).then(|| {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut hex = String::with_capacity(raw.len() * 2);
        for b in raw {
            hex.push(char::from(HEX[usize::from(b >> 4)]));
            hex.push(char::from(HEX[usize::from(b & 15)]));
        }
        hex
    });
    (text, encoded)
}
