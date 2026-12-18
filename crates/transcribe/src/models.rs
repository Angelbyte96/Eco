//! Model files: where they live, how they are downloaded and verified.
//!
//! Models are never stored in the repository. They are downloaded on first
//! use into `~/.local/share/eco/models/`, written to a temporary file that is
//! unique to each download while in flight, checked against a pinned SHA-256
//! and only then atomically renamed into place. A half-downloaded or corrupted
//! file is never mistaken for a model, and two concurrent downloads never
//! write to the same file.

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// A downloadable model with its pinned size and checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Human-readable name shown in progress messages.
    pub label: &'static str,
    /// File name inside the models directory.
    pub file_name: &'static str,
    pub url: &'static str,
    /// Expected size in bytes.
    pub size: u64,
    /// Expected SHA-256, lowercase hex.
    pub sha256: &'static str,
}

/// Whisper large-v3-turbo (ggml), multilingual.
pub const WHISPER_LARGE_V3_TURBO: ModelSpec = ModelSpec {
    label: "Whisper large-v3-turbo",
    file_name: "ggml-large-v3-turbo.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo.bin",
    size: 1_624_555_275,
    sha256: "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
};

/// Silero VAD v6.2.0 in ggml format, used by whisper.cpp's VAD.
pub const SILERO_VAD: ModelSpec = ModelSpec {
    label: "Silero VAD",
    file_name: "ggml-silero-v6.2.0.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin",
    size: 885_098,
    sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
};

/// Every model Eco needs for dictation.
pub const REQUIRED_MODELS: [ModelSpec; 2] = [WHISPER_LARGE_V3_TURBO, SILERO_VAD];

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("no se pudo descargar {label}: {reason}")]
    Download { label: &'static str, reason: String },
    #[error(
        "el archivo descargado de {label} está corrupto (checksum distinto). Volvé a intentar la descarga."
    )]
    ChecksumMismatch { label: &'static str },
    #[error("el archivo descargado de {label} tiene {actual} bytes, se esperaban {expected}")]
    SizeMismatch {
        label: &'static str,
        expected: u64,
        actual: u64,
    },
    #[error("error de archivo en {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl ModelError {
    fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    /// True when the failure is caused by a full disk.
    pub fn is_disk_full(&self) -> bool {
        matches!(self, Self::Io { source, .. } if source.kind() == std::io::ErrorKind::StorageFull)
    }
}

/// Download progress for one model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
}

impl DownloadProgress {
    /// Completed fraction in `[0.0, 1.0]`.
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.downloaded as f64 / self.total as f64).min(1.0)
        }
    }
}

/// Final path of `spec` inside `models_dir`.
pub fn model_path(models_dir: &Path, spec: &ModelSpec) -> PathBuf {
    models_dir.join(spec.file_name)
}

/// True when the model file exists with the expected size.
///
/// The checksum is verified once at download time; at startup only the size
/// is checked so opening the app stays instant.
pub fn is_installed(models_dir: &Path, spec: &ModelSpec) -> bool {
    std::fs::metadata(model_path(models_dir, spec))
        .is_ok_and(|m| m.is_file() && m.len() == spec.size)
}

/// Downloads `spec` into `models_dir` unless it is already installed.
///
/// Returns the final path of the model.
pub fn ensure_model(
    models_dir: &Path,
    spec: &ModelSpec,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<PathBuf, ModelError> {
    let dest = model_path(models_dir, spec);
    if is_installed(models_dir, spec) {
        return Ok(dest);
    }
    std::fs::create_dir_all(models_dir).map_err(|e| ModelError::io(models_dir, e))?;
    tracing::info!(url = spec.url, "descargando modelo");
    let download_error = |reason: String| ModelError::Download {
        label: spec.label,
        reason,
    };
    let response = ureq::get(spec.url)
        .call()
        .map_err(|e| download_error(e.to_string()))?;
    let reader = response.into_body().into_reader();
    install_from_reader(reader, &dest, spec, on_progress)?;
    Ok(dest)
}

/// Streams `reader` into `dest`, verifying size and SHA-256 before the file
/// becomes visible under its final name.
///
/// The bytes go to a temporary file created exclusively for this call in the
/// destination directory, so concurrent installs of the same model cannot
/// truncate or interleave each other's data. The temporary file is deleted on
/// every error path and atomically renamed over `dest` only after verification.
pub fn install_from_reader(
    mut reader: impl Read,
    dest: &Path,
    spec: &ModelSpec,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), ModelError> {
    let dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let mut part = tempfile::Builder::new()
        .prefix(&format!(".{}.", spec.file_name))
        .suffix(".part")
        .tempfile_in(dir)
        .map_err(|e| ModelError::io(dir, e))?;
    let part_path = part.path().to_path_buf();
    write_verified(
        &mut reader,
        part.as_file_mut(),
        &part_path,
        spec,
        on_progress,
    )?;
    // Dropping `part` on any earlier return deletes the temporary file.
    part.persist(dest)
        .map_err(|e| ModelError::io(dest, e.error))?;
    Ok(())
}

fn write_verified(
    reader: &mut impl Read,
    file: &mut File,
    part: &Path,
    spec: &ModelSpec,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), ModelError> {
    let mut writer = std::io::BufWriter::new(&mut *file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 256 * 1024];
    let mut downloaded = 0_u64;
    let mut last_reported = 0_u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| ModelError::Download {
            label: spec.label,
            reason: e.to_string(),
        })?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        hasher.update(chunk);
        writer
            .write_all(chunk)
            .map_err(|e| ModelError::io(part, e))?;
        downloaded += n as u64;
        // Report roughly every 1 MiB to keep callers cheap.
        if downloaded - last_reported >= 1 << 20 {
            last_reported = downloaded;
            on_progress(DownloadProgress {
                downloaded,
                total: spec.size,
            });
        }
    }
    writer.flush().map_err(|e| ModelError::io(part, e))?;
    drop(writer);
    file.sync_all().map_err(|e| ModelError::io(part, e))?;
    on_progress(DownloadProgress {
        downloaded,
        total: spec.size,
    });

    if downloaded != spec.size {
        return Err(ModelError::SizeMismatch {
            label: spec.label,
            expected: spec.size,
            actual: downloaded,
        });
    }
    if hex::encode(hasher.finalize()) != spec.sha256 {
        return Err(ModelError::ChecksumMismatch { label: spec.label });
    }
    Ok(())
}

/// Computes the SHA-256 of an existing file (used by `eco models verify`).
pub fn sha256_file(path: &Path) -> Result<String, ModelError> {
    let file = File::open(path).map_err(|e| ModelError::io(path, e))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    std::io::copy(&mut reader, &mut hasher).map_err(|e| ModelError::io(path, e))?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &[u8] = b"hola mundo";
    // sha256("hola mundo")
    const DATA_SHA: &str = "0b894166d3336435c800bea36ff21b29eaa801a52f584c006c49289a0dcf6e2f";

    fn spec(sha256: &'static str, size: u64) -> ModelSpec {
        ModelSpec {
            label: "prueba",
            file_name: "prueba.bin",
            url: "http://invalid.invalid/prueba.bin",
            size,
            sha256,
        }
    }

    /// Names of every entry in `dir`, sorted.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Yields the first `ok_bytes` of `DATA`, then fails like a dropped connection.
    struct FailingReader {
        sent: usize,
        ok_bytes: usize,
    }

    impl Read for FailingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.sent >= self.ok_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "se cortó la red",
                ));
            }
            let n = (self.ok_bytes - self.sent).min(buf.len());
            buf[..n].copy_from_slice(&DATA[self.sent..self.sent + n]);
            self.sent += n;
            Ok(n)
        }
    }

    #[test]
    fn installs_file_when_checksum_matches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, DATA.len() as u64);
        let dest = model_path(dir.path(), &s);
        let mut last = None;
        install_from_reader(DATA, &dest, &s, &mut |p| last = Some(p)).expect("install");
        assert_eq!(std::fs::read(&dest).expect("read"), DATA);
        assert!(is_installed(dir.path(), &s));
        assert_eq!(
            entries(dir.path()),
            vec!["prueba.bin"],
            "no temporary file left behind"
        );
        assert_eq!(
            last,
            Some(DownloadProgress {
                downloaded: DATA.len() as u64,
                total: DATA.len() as u64
            })
        );
        assert_eq!(sha256_file(&dest).expect("hash"), DATA_SHA);
    }

    #[test]
    fn rejects_checksum_mismatch_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec("00", DATA.len() as u64);
        let dest = model_path(dir.path(), &s);
        let err = install_from_reader(DATA, &dest, &s, &mut |_| {}).expect_err("must fail");
        assert!(matches!(err, ModelError::ChecksumMismatch { .. }), "{err}");
        assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
        assert!(!is_installed(dir.path(), &s));
    }

    #[test]
    fn read_error_mid_stream_leaves_nothing_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, DATA.len() as u64);
        let dest = model_path(dir.path(), &s);
        let reader = FailingReader {
            sent: 0,
            ok_bytes: 4,
        };
        let err = install_from_reader(reader, &dest, &s, &mut |_| {}).expect_err("must fail");
        assert!(matches!(err, ModelError::Download { .. }), "{err}");
        assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
    }

    #[test]
    fn concurrent_installs_never_share_a_temporary_file() {
        // A slow install (stalled mid-stream) must not be truncated by another
        // install of the same model that runs to completion meanwhile.
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, DATA.len() as u64);
        let dest = model_path(dir.path(), &s);

        struct Interleaved<'a> {
            sent: usize,
            dest: &'a Path,
            spec: ModelSpec,
        }
        impl Read for Interleaved<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.sent == 4 {
                    // Second download completes while the first is half-written.
                    install_from_reader(DATA, self.dest, &self.spec, &mut |_| {})
                        .map_err(std::io::Error::other)?;
                }
                let n = (DATA.len() - self.sent).min(4).min(buf.len());
                buf[..n].copy_from_slice(&DATA[self.sent..self.sent + n]);
                self.sent += n;
                Ok(n)
            }
        }

        let first = Interleaved {
            sent: 0,
            dest: &dest,
            spec: s,
        };
        install_from_reader(first, &dest, &s, &mut |_| {}).expect("first install");
        assert_eq!(std::fs::read(&dest).expect("read"), DATA);
        assert_eq!(entries(dir.path()), vec!["prueba.bin"]);
    }

    #[test]
    fn rejects_truncated_download() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, 100);
        let dest = model_path(dir.path(), &s);
        let err = install_from_reader(DATA, &dest, &s, &mut |_| {}).expect_err("must fail");
        assert!(
            matches!(
                err,
                ModelError::SizeMismatch {
                    expected: 100,
                    actual: 10,
                    ..
                }
            ),
            "{err}"
        );
        assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
    }

    #[test]
    fn installed_requires_exact_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, 3);
        std::fs::write(model_path(dir.path(), &s), DATA).expect("write");
        assert!(!is_installed(dir.path(), &s));
    }

    #[test]
    fn progress_fraction_is_clamped() {
        assert_eq!(
            DownloadProgress {
                downloaded: 5,
                total: 10
            }
            .fraction(),
            0.5
        );
        assert_eq!(
            DownloadProgress {
                downloaded: 1,
                total: 0
            }
            .fraction(),
            0.0
        );
    }
}
