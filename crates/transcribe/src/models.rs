//! Model files: where they live, how they are downloaded and verified.
//!
//! Models are never stored in the repository. They are downloaded on first
//! use into `~/.local/share/eco/models/`, written to a `.part` file while in
//! flight, checked against a pinned SHA-256 and only then renamed into place,
//! so a half-downloaded or corrupted file is never mistaken for a model.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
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
    #[error("el archivo descargado de {label} está corrupto (checksum distinto). Volvé a intentar la descarga.")]
    ChecksumMismatch { label: &'static str },
    #[error("el archivo descargado de {label} tiene {actual} bytes, se esperaban {expected}")]
    SizeMismatch {
        label: &'static str,
        expected: u64,
        actual: u64,
    },
    #[error("error de archivo en {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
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
    std::fs::metadata(model_path(models_dir, spec)).is_ok_and(|m| m.is_file() && m.len() == spec.size)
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
pub fn install_from_reader(
    mut reader: impl Read,
    dest: &Path,
    spec: &ModelSpec,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), ModelError> {
    let part = dest.with_extension("part");
    let result = write_verified(&mut reader, &part, spec, on_progress)
        .and_then(|()| std::fs::rename(&part, dest).map_err(|e| ModelError::io(dest, e)));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

fn write_verified(
    reader: &mut impl Read,
    part: &Path,
    spec: &ModelSpec,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), ModelError> {
    let file = File::create(part).map_err(|e| ModelError::io(part, e))?;
    let mut writer = BufWriter::new(file);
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
        writer.write_all(chunk).map_err(|e| ModelError::io(part, e))?;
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
    writer
        .into_inner()
        .map_err(|e| ModelError::io(part, e.into_error()))?
        .sync_all()
        .map_err(|e| ModelError::io(part, e))?;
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

    #[test]
    fn installs_file_when_checksum_matches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, DATA.len() as u64);
        let dest = model_path(dir.path(), &s);
        let mut last = None;
        install_from_reader(DATA, &dest, &s, &mut |p| last = Some(p)).expect("install");
        assert_eq!(std::fs::read(&dest).expect("read"), DATA);
        assert!(is_installed(dir.path(), &s));
        assert!(!dest.with_extension("part").exists());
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
        assert!(!dest.exists());
        assert!(!dest.with_extension("part").exists());
        assert!(!is_installed(dir.path(), &s));
    }

    #[test]
    fn rejects_truncated_download() {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = spec(DATA_SHA, 100);
        let dest = model_path(dir.path(), &s);
        let err = install_from_reader(DATA, &dest, &s, &mut |_| {}).expect_err("must fail");
        assert!(
            matches!(err, ModelError::SizeMismatch { expected: 100, actual: 10, .. }),
            "{err}"
        );
        assert!(!dest.exists());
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
        assert_eq!(DownloadProgress { downloaded: 5, total: 10 }.fraction(), 0.5);
        assert_eq!(DownloadProgress { downloaded: 1, total: 0 }.fraction(), 0.0);
    }
}
