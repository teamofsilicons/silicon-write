//! Uploaded files: images in docs, and the originals of files people opened. They are in an S3 bucket;
//! on a developer's machine a folder does too. The row in `assets` holds the file's name there (`path`).
//!
//! The order keeps every file, even if a copy stops in between: a file is saved before its row, and a row
//! is deleted before its file. What can be left over is a file without a row, never a row without a file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use aws_sdk_s3::error::DisplayErrorContext;
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::primitives::ByteStream;

use crate::config::Storage;
use crate::error::ApiError;
use crate::state::AppState;

pub enum Files {
    Folder(PathBuf),
    Bucket { client: aws_sdk_s3::Client, bucket: String },
}

impl Files {
    pub async fn new(storage: &Storage) -> Files {
        match &storage.bucket {
            Some(bucket) => Files::Bucket { client: client(storage.endpoint.as_deref()).await, bucket: bucket.clone() },
            None => Files::Folder(storage.folder.clone()),
        }
    }

    pub async fn save(&self, name: &str, content_type: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        match self {
            Files::Folder(folder) => {
                let path = folder.join(plain(name)?);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(&path, bytes).await?;
            }
            Files::Bucket { client, bucket } => {
                client
                    .put_object()
                    .bucket(bucket)
                    .key(plain(name)?)
                    .content_type(content_type)
                    .body(ByteStream::from(bytes))
                    .send()
                    .await
                    .map_err(|e| anyhow::anyhow!("saving a file failed: {}", DisplayErrorContext(e)))?;
            }
        }
        Ok(())
    }

    /// The file, or None when there is none with this name.
    pub async fn read(&self, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
        match self {
            Files::Folder(folder) => match tokio::fs::read(folder.join(plain(name)?)).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            Files::Bucket { client, bucket } => {
                let object = match client.get_object().bucket(bucket).key(plain(name)?).send().await {
                    Ok(object) => object,
                    Err(e) if e.as_service_error().is_some_and(GetObjectError::is_no_such_key) => return Ok(None),
                    Err(e) => anyhow::bail!("reading a file failed: {}", DisplayErrorContext(e)),
                };
                Ok(Some(object.body.collect().await.context("reading a file stopped halfway")?.to_vec()))
            }
        }
    }

    /// The names of all files.
    pub async fn names(&self) -> anyhow::Result<Vec<String>> {
        match self {
            Files::Folder(folder) => names_in(folder),
            Files::Bucket { client, bucket } => {
                let mut pages = client.list_objects_v2().bucket(bucket).prefix("assets/").into_paginator().send();
                let mut names = vec![];
                while let Some(page) = pages.next().await {
                    let page = page.map_err(|e| anyhow::anyhow!("listing the bucket failed: {}", DisplayErrorContext(e)))?;
                    names.extend(page.contents().iter().filter_map(|object| object.key()).map(str::to_owned));
                }
                Ok(names)
            }
        }
    }

    /// Deletes the file. One that is gone already is fine.
    pub async fn delete(&self, name: &str) -> anyhow::Result<()> {
        match self {
            Files::Folder(folder) => match tokio::fs::remove_file(folder.join(plain(name)?)).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Files::Bucket { client, bucket } => {
                client
                    .delete_object()
                    .bucket(bucket)
                    .key(plain(name)?)
                    .send()
                    .await
                    .map_err(|e| anyhow::anyhow!("deleting a file failed: {}", DisplayErrorContext(e)))?;
                Ok(())
            }
        }
    }
}

/// What people are told when the files can't be reached, for example because this copy has no rights to the
/// bucket for a moment. That says nothing about the file: it is neither lost nor saved.
pub fn try_again(error: anyhow::Error) -> ApiError {
    tracing::error!(%error, "the files can't be reached");
    ApiError::unavailable("Files can't be reached right now.").hint("Try again in a moment.")
}

/// S3 with whatever rights this program has where it runs (the SDK's normal chain: in a pod, Pod Identity).
pub async fn client(endpoint: Option<&str>) -> aws_sdk_s3::Client {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .timeout_config(aws_config::timeout::TimeoutConfig::builder().connect_timeout(Duration::from_secs(5)).operation_timeout(Duration::from_secs(60)).build());
    if endpoint.is_some() && std::env::var_os("AWS_REGION").is_none() {
        // A stand-in for S3 has no regions, but requests are signed for one.
        loader = loader.region(aws_config::Region::new("us-east-1"));
    }
    let shared = loader.load().await;
    let mut config = aws_sdk_s3::config::Builder::from(&shared);
    if let Some(endpoint) = endpoint {
        config = config.endpoint_url(endpoint).force_path_style(true);
    }
    aws_sdk_s3::Client::from_conf(config.build())
}

/// A name as `content::store_asset` makes them. Anything else never came from here.
pub fn plain(name: &str) -> anyhow::Result<&str> {
    let fine = name.starts_with("assets/")
        && name.split('/').all(|part| !part.is_empty() && !part.starts_with('.') && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')));
    anyhow::ensure!(fine, "a saved file has a name that isn't ours");
    Ok(name)
}

/// The names of all files in a folder, as rows have them.
pub fn names_in(from: &Path) -> anyhow::Result<Vec<String>> {
    let (mut names, mut folders) = (vec![], vec![from.join("assets")]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            } else if let Ok(name) = entry.path().strip_prefix(from) {
                names.push(name.to_string_lossy().into_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Deletes the files of docs that were deleted for good. Their names are written down in the same step
/// that deletes the docs (`files_to_delete`), so a copy that stops in between leaves the rest for another.
pub async fn delete_worker(state: AppState) {
    crate::timed::every(&state, Duration::from_secs(30), "deleting files", || delete_due(&state)).await;
}

/// Deletes the files that are due. Deleting twice does no harm, so the lease is only there to share work.
async fn delete_due(state: &AppState) -> anyhow::Result<()> {
    while !state.stopping.begun() {
        let due: Vec<String> = sqlx::query_scalar(
            "update files_to_delete set next_at = now() + interval '5 minutes'
             where path in (select path from files_to_delete where next_at <= now() order by next_at limit 20 for update skip locked)
             returning path",
        )
        .fetch_all(&state.db)
        .await?;
        if due.is_empty() {
            break;
        }
        for name in due {
            if state.stopping.begun() {
                break;
            }
            // It stays on the list until it is really gone, and doesn't hold up the others.
            if let Err(error) = delete(state, vec![name]).await {
                tracing::warn!(%error, "deleting a file failed; it stays on the list");
            }
        }
    }
    Ok(())
}

/// Deletes files that are on the list, and takes them off it.
pub async fn delete(state: &AppState, names: Vec<String>) -> anyhow::Result<()> {
    for name in names {
        state.files.delete(&name).await?;
        sqlx::query("delete from files_to_delete where path = $1").bind(&name).execute(&state.db).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_from_here_are_used() {
        assert!(plain("assets/01/a_0193c7b2").is_ok());
        for odd in ["", "assets", "assets/", "assets/../secret", "/etc/passwd", "assets/a/./b", "assets//b", "other/a", "assets/é", "assets/.hidden"] {
            assert!(plain(odd).is_err(), "{odd}");
        }
    }

    #[tokio::test]
    async fn a_folder_keeps_files() {
        let folder = tempfile::tempdir().unwrap();
        let files = Files::Folder(folder.path().to_owned());
        assert_eq!(files.read("assets/ab/a_1").await.unwrap(), None);
        files.save("assets/ab/a_1", "image/png", b"bytes".to_vec()).await.unwrap();
        assert_eq!(files.read("assets/ab/a_1").await.unwrap().as_deref(), Some(&b"bytes"[..]));
        assert_eq!(files.names().await.unwrap(), ["assets/ab/a_1"]);
        files.delete("assets/ab/a_1").await.unwrap();
        files.delete("assets/ab/a_1").await.unwrap();
        assert_eq!(files.read("assets/ab/a_1").await.unwrap(), None);
    }
}
