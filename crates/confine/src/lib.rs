//! Runs a helper program (a document converter, a calculator) on input nobody can trust, locked in so
//! that a broken or malicious file gets nothing: no network, no secrets, no other files, no other
//! processes. It needs no rights and no other program, so it works in a pod that runs as a normal user.
//! The box is for Linux only; elsewhere this crate has just the [`Folder`].
//!
//! The caller says which files may be read, which one folder may be written and what is in the
//! environment. Between `fork` and the start of the program, the new process locks itself in; what it
//! starts later is locked in the same way, and nothing can take a lock off again:
//!
//! - **Files:** Landlock. Everything that was not named is refused, `/proc` of the server too.
//! - **Network and the rest of the system:** a seccomp filter (`filter.rs`).
//! - **Open files** of the server are closed. The environment starts empty.
//! - **Limits:** time, memory, file size, the size of the folder, output, and number of processes.
//!
//! **LibreOffice** needs two things: start `soffice.bin` itself, because its starter `soffice` insists on a
//! socket in `/tmp`, and name its folder in `OSL_SOCKET_PATH`. When it ends with 81, start it once more.
//!
//! If any part can't be set up, the program does not start. [`check`] tells a server that at its start.

#![cfg(unix)]

mod folder;
pub use folder::Folder;

#[cfg(target_os = "linux")]
mod filter;
#[cfg(target_os = "linux")]
mod landlock;
#[cfg(target_os = "linux")]
mod run;
#[cfg(target_os = "linux")]
mod watch;
#[cfg(target_os = "linux")]
pub use run::*;
#[cfg(all(test, target_os = "linux"))]
mod tests;
