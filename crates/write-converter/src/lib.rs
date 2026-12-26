//! Converting files with Pandoc, LibreOffice, Poppler and ffmpeg. People open files nobody has checked, so
//! this is the only place that touches them, and it is kept apart:
//!
//! - It does a few fixed things ([`OPERATIONS`]). Nobody can send a program name or an argument.
//! - Everything a conversion needs is sent along and everything it makes is sent back, as a [`Parcel`]. It
//!   calls nobody and keeps nothing.
//! - Each program runs in the box of `crates/confine`, so one person's file can't reach another's.
//!
//! The backend sends its work here over HTTP (`main.rs`). On a developer's machine it may use [`Converter`]
//! directly.

mod parcel;
mod pictures;

use std::process::ExitStatus;
use std::time::Duration;

use confine::Folder;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};
use write_doc::pandoc;

pub use parcel::Parcel;
pub use pictures::{content_type, image_extension, image_type};

/// The longest one program may run.
const TIME: Duration = Duration::from_secs(120);
const AUDIO_TIME: Duration = Duration::from_secs(60);

/// What can be asked for:
///
/// | name | gets | gives |
/// | --- | --- | --- |
/// | `web-page` | `input.html` | `tree.json`, Pandoc's tree |
/// | `office` | `input.docx`, `.doc`, `.odt` or `.rtf` | `tree.json`, and the pictures in it with their types (`pictures`) |
/// | `picture` | `image.<kind>` | `image.png` |
/// | `pdf-pages` | `input.pdf` | `pages` |
/// | `pdf-text` | `input.pdf` | `text.txt` |
/// | `download` | `tree.json`, its pictures, `format`, `toc` | `doc.<format>` |
/// | `sound` | `recording` | `sound.pcm`, 16 kHz, one channel |
pub const OPERATIONS: [&str; 7] = ["web-page", "office", "picture", "pdf-pages", "pdf-text", "download", "sound"];

#[derive(Debug)]
pub enum Failure {
    /// The file is the problem; the text says why.
    Unreadable(String),
    TooLong,
    /// Others are being converted; ask again later.
    Busy,
    /// Nothing can be converted here at all; the text is for the log.
    Off(String),
    Asked(String),
    Internal(String),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure::Internal(error.to_string())
    }
}

/// Where the programs are.
#[derive(Debug, Clone)]
pub struct Programs {
    pub pandoc: String,
    pub soffice: String,
    pub pdftotext: String,
    pub ffmpeg: String,
}

impl Default for Programs {
    fn default() -> Self {
        Programs { pandoc: "pandoc".into(), soffice: "soffice".into(), pdftotext: "pdftotext".into(), ffmpeg: "ffmpeg".into() }
    }
}

pub struct Converter {
    programs: Programs,
    /// Whether the programs run in the box. Only a developer's machine may do without.
    boxed: bool,
    slots: Semaphore,
}

impl Converter {
    pub fn new(programs: Programs, boxed: bool, at_once: usize) -> Converter {
        Converter { programs, boxed, slots: Semaphore::new(at_once) }
    }

    /// A place for one conversion: each may use a lot of memory and space, so only a few run side by side.
    /// None when no place got free in time.
    pub async fn slot(&self, wait: Duration) -> Option<SemaphorePermit<'_>> {
        tokio::time::timeout(wait, self.slots.acquire()).await.ok()?.ok()
    }

    /// Does one of the [`OPERATIONS`]. The caller holds a [`Converter::slot`].
    pub async fn convert(&self, operation: &str, parcel: Parcel) -> Result<Parcel, Failure> {
        let folder = Folder::new()?;
        for (name, bytes) in &parcel.files {
            folder.write(name, bytes).map_err(|e| Failure::Asked(format!("{name}: {e}")))?;
        }
        let names: Vec<String> = parcel.files.into_iter().map(|(name, _)| name).collect();
        let only = |allowed: &[&str]| match &names[..] {
            [one] if allowed.contains(&one.as_str()) => Ok(one.clone()),
            _ => Err(Failure::Asked(format!("`{operation}` takes one file: {}", allowed.join(" or ")))),
        };
        match operation {
            "web-page" => {
                only(&["input.html"])?;
                // No images are extracted: Pandoc would try to download whatever a web page links to.
                let tree = self.run(&folder, &self.programs.pandoc, &["-f", "html", "-t", "json", "input.html"], TIME).await?;
                Ok(Parcel::of("tree.json", tree))
            }
            "office" => self.office(&folder, &only(&["input.docx", "input.doc", "input.odt", "input.rtf"])?).await,
            "picture" => {
                let [name] = &names[..] else { return Err(Failure::Asked("`picture` takes one file".into())) };
                let png = self.as_png(&folder, name).await?.ok_or_else(|| Failure::Unreadable("it isn't a picture".into()))?;
                Ok(Parcel::of("image.png", png))
            }
            "pdf-pages" => {
                only(&["input.pdf"])?;
                // Poppler installs `pdfinfo` beside `pdftotext`.
                let program = std::path::Path::new(&self.programs.pdftotext).with_file_name("pdfinfo");
                let output = self.run(&folder, &program.to_string_lossy(), &["input.pdf"], TIME).await?;
                let pages = String::from_utf8_lossy(&output)
                    .lines()
                    .find_map(|line| line.strip_prefix("Pages:").and_then(|n| n.trim().parse::<u64>().ok()))
                    .unwrap_or(0);
                Ok(Parcel { about: json!({ "pages": pages }), files: vec![] })
            }
            "pdf-text" => {
                only(&["input.pdf"])?;
                Ok(Parcel::of("text.txt", self.run(&folder, &self.programs.pdftotext, &["-enc", "UTF-8", "input.pdf", "-"], TIME).await?))
            }
            "download" => self.download(&folder, &parcel.about).await,
            "sound" => {
                only(&["recording"])?;
                let args = [
                    "-nostdin", "-v", "error", "-threads", "1", "-protocol_whitelist", "file,pipe", "-i", "recording", "-map", "0:a:0", "-t", "1801", "-ac", "1", "-ar", "16000",
                    "-f", "s16le", "pipe:1",
                ];
                Ok(Parcel::of("sound.pcm", self.run(&folder, &self.programs.ffmpeg, &args, AUDIO_TIME).await?))
            }
            _ => Err(Failure::Asked(format!("There is no operation `{operation}`."))),
        }
    }

    /// Word files go through Pandoc with Silicon Write's own reader, which keeps colours. The other formats
    /// become Word files first: LibreOffice's keep what Pandoc's readers for them drop.
    async fn office(&self, folder: &Folder, name: &str) -> Result<Parcel, Failure> {
        if name != "input.docx" {
            self.run(folder, &self.programs.soffice, &["--headless", "--norestore", "--convert-to", "docx", "--outdir", ".", name], TIME).await?;
            folder.read("input.docx").map_err(|_| Failure::Unreadable("it may be damaged, or be another kind of file with that name".into()))?;
        }
        folder.write("docx.lua", pandoc::DOCX_READER.as_bytes())?;
        let tree = self.run(folder, &self.programs.pandoc, &["-f", "docx.lua", "-t", "json", "--extract-media", "media", "input.docx"], TIME).await?;
        let doc = pandoc::from_pandoc(&serde_json::from_slice::<Value>(&tree).map_err(|e| Failure::Internal(e.to_string()))?);
        let mut parcel = Parcel::of("tree.json", tree);
        let mut types = serde_json::Map::new();
        for src in pandoc::images(&doc) {
            if types.contains_key(&src) || !src.starts_with("media/") {
                continue;
            }
            let Ok(data) = folder.read(&src) else { continue };
            // Ones browsers can't show (Word's EMF and WMF drawings, TIFF, BMP) become PNGs.
            let (data, kind) = match image_type(&data) {
                Some(kind) => (data, kind),
                None => {
                    let ext = std::path::Path::new(&src).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                    let apart = Folder::new()?;
                    let name = format!("image.{ext}");
                    let png = match apart.write(&name, &data) {
                        Ok(()) => self.as_png(&apart, &name).await.ok().flatten(),
                        Err(_) => None,
                    };
                    png.map_or((data, content_type(&src)), |png| (png, "image/png"))
                }
            };
            types.insert(src.clone(), json!(kind));
            parcel.files.push((src, data));
        }
        parcel.about = json!({ "pictures": types });
        Ok(parcel)
    }

    /// A picture (`image.<kind>`: emf, wmf, tiff, bmp…) drawn as a PNG by LibreOffice; None when it can't.
    async fn as_png(&self, folder: &Folder, name: &str) -> Result<Option<Vec<u8>>, Failure> {
        let ext = name.strip_prefix("image.").unwrap_or("");
        if ext.is_empty() || ext == "png" || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(Failure::Asked("`picture` takes image.<kind>".into()));
        }
        match self.run(folder, &self.programs.soffice, &["--headless", "--norestore", "--convert-to", "png", "--outdir", ".", name], TIME).await {
            Ok(_) => Ok(folder.read("image.png").ok().filter(|png| image_type(png) == Some("image/png"))),
            Err(Failure::Unreadable(_)) => Ok(None),
            Err(other) => Err(other),
        }
    }

    async fn download(&self, folder: &Folder, about: &Value) -> Result<Parcel, Failure> {
        let format = about["format"].as_str().unwrap_or("");
        let toc = about["toc"].as_bool().unwrap_or(false).then_some("--toc");
        match format {
            "txt" => Ok(Parcel::of("doc.txt", self.run(folder, &self.programs.pandoc, &["-f", "json", "-t", "plain", "--wrap=none", "tree.json"], TIME).await?)),
            "html" => {
                let mut args = vec!["-f", "json", "-t", "html5", "--standalone", "--embed-resources", "--mathml"];
                args.extend(toc);
                args.push("tree.json");
                Ok(Parcel::of("doc.html", self.run(folder, &self.programs.pandoc, &args, TIME).await?))
            }
            "docx" | "doc" | "odt" | "rtf" | "pdf" => {
                folder.write("colours.lua", pandoc::DOCX_FILTER.as_bytes())?;
                let mut args = vec!["-f", "json", "-t", "docx", "--lua-filter", "colours.lua", "-o", "doc.docx"];
                args.extend(toc);
                args.push("tree.json");
                self.run(folder, &self.programs.pandoc, &args, TIME).await?;
                if format != "docx" {
                    self.run(folder, &self.programs.soffice, &["--headless", "--norestore", "--convert-to", format, "--outdir", ".", "doc.docx"], TIME).await?;
                }
                let name = format!("doc.{format}");
                let bytes = folder.read(&name).map_err(|e| Failure::Internal(format!("no {name} was made: {e}")))?;
                Ok(Parcel::of(&name, bytes))
            }
            other => Err(Failure::Asked(format!("There is no format `{other}`."))),
        }
    }

    async fn run(&self, folder: &Folder, program: &str, args: &[&str], time: Duration) -> Result<Vec<u8>, Failure> {
        let begun = std::time::Instant::now();
        let (status, stdout, stderr) = if self.boxed { in_the_box(folder, program, args, time).await? } else { openly(folder, program, args, time).await? };
        if !status.success() {
            // Nothing here may quote the file.
            tracing::warn!(program, ended = %status, ms = begun.elapsed().as_millis() as u64, "a program didn't end well");
            if program == self.programs.soffice && status.code().is_some_and(office_is_broken) {
                return Err(Failure::Off(format!("LibreOffice doesn't work here: {status}")));
            }
            let stderr = String::from_utf8_lossy(&stderr);
            return Err(Failure::Unreadable(stderr.lines().last().unwrap_or("unknown error").to_owned()));
        }
        Ok(stdout)
    }
}

/// Whether LibreOffice ended with this code because it can't work here, whatever the file is: 1 when it
/// couldn't start, 77 when it couldn't make its profile, say, and 81 when it asks again to be started again.
/// It ends with 0 when it can't read a file, and then there is no result.
fn office_is_broken(code: i32) -> bool {
    matches!(code, 1 | 77 | 81)
}

/// What the converters may read besides the system's programs: fonts, LibreOffice's own settings, and who
/// the users are, which it asks for when it makes its profile.
#[cfg(target_os = "linux")]
const SETTINGS: [&str; 7] = ["/etc/fonts", "/etc/alternatives", "/etc/libreoffice", "/etc/passwd", "/etc/group", "/etc/nsswitch.conf", "/var/cache/fontconfig"];

#[cfg(target_os = "linux")]
async fn in_the_box(folder: &Folder, program: &str, args: &[&str], time: Duration) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), Failure> {
    let home = folder.path().as_os_str().to_owned();
    let mut read = confine::system_files();
    read.extend(SETTINGS.map(Into::into));
    let run = confine::Confined {
        program: program.into(),
        args: args.iter().map(Into::into).collect(),
        read,
        folder: folder.clone(),
        env: vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("LANG".into(), "C.UTF-8".into()),
            // LibreOffice makes its profile here, a new one for each run.
            ("HOME".into(), home.clone()),
            ("TMPDIR".into(), home.clone()),
            // It talks to itself through a socket here, because the box doesn't allow one in /tmp.
            ("OSL_SOCKET_PATH".into(), home),
        ],
        // None of the converters starts another program. So one file can never use more memory than one
        // process may, which the pod's limit allows for (deploy/pod.yaml).
        limits: confine::Limits { time, processes: 1, ..Default::default() },
    };
    let mut result = run.clone().run(None).await;
    show(folder, program, &result);
    // How LibreOffice asks to be started again. Its starter would do that.
    if matches!(&result, Ok(output) if output.status.code() == Some(81)) {
        result = run.run(None).await;
        show(folder, program, &result);
    }
    match result {
        Ok(output) => Ok((output.status, output.stdout, output.stderr)),
        Err(confine::Error::TooLong) => Err(Failure::TooLong),
        Err(confine::Error::TooMuch(what)) => Err(Failure::Unreadable(format!("converting it takes too much {what}"))),
        Err(confine::Error::NotInstalled) => Err(Failure::Off(format!("{program} isn't installed"))),
        Err(error @ confine::Error::NoBox(_)) => Err(Failure::Off(error.to_string())),
        Err(error) => Err(Failure::Internal(error.to_string())),
    }
}

/// For our own tests only (`CONVERTER_SHOW_FAILURES=1`, set in deploy/pods/lib.sh): everything about a
/// program that didn't end well. It quotes the file, so never set it where people's files are converted.
#[cfg(target_os = "linux")]
fn show(folder: &Folder, program: &str, result: &Result<confine::Output, confine::Error>) {
    if std::env::var("CONVERTER_SHOW_FAILURES").as_deref() != Ok("1") {
        return;
    }
    let (how, stdout, stderr) = match result {
        Ok(output) if output.status.success() => return,
        Ok(output) => (output.status.to_string(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned()),
        Err(error) => (format!("{error:?}"), String::new(), String::new()),
    };
    let list = std::process::Command::new("ls").arg("-laR").arg(folder.path()).output();
    let left = list.map_or_else(|error| error.to_string(), |list| String::from_utf8_lossy(&list.stdout).into_owned());
    tracing::warn!(program, how, stdout, stderr, left, "shown for the test");
}

#[cfg(not(target_os = "linux"))]
async fn in_the_box(_: &Folder, _: &str, _: &[&str], _: Duration) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), Failure> {
    Err(Failure::Off("the box around the converters is for Linux only".into()))
}

/// Without the box, on a developer's machine.
async fn openly(folder: &Folder, program: &str, args: &[&str], time: Duration) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), Failure> {
    let child = tokio::process::Command::new(program)
        .args(args)
        .current_dir(folder.path())
        .env("HOME", folder.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Failure::Off(format!("{program} couldn't start: {e}")))?;
    let output = tokio::time::timeout(time, child.wait_with_output()).await.map_err(|_| Failure::TooLong)??;
    Ok((output.status, output.stdout, output.stderr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_broken_libreoffice_is_not_the_files_fault() {
        // `false` ends with 1, `true` with 0 and without a result.
        let read = async |soffice: &str| {
            let converter = Converter::new(Programs { soffice: soffice.into(), ..Programs::default() }, false, 1);
            converter.convert("office", Parcel::of("input.doc", b"some letter".to_vec())).await
        };
        assert!(matches!(read("false").await, Err(Failure::Off(_))));
        assert!(matches!(read("true").await, Err(Failure::Unreadable(_))));
        assert!(office_is_broken(77) && !office_is_broken(79));
    }
}
