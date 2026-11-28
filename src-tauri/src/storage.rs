use anyhow::{bail, Context, Result};
use collage_core::{validate_project, Project};
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Seek, Write}, path::{Path, PathBuf}, sync::atomic::AtomicBool};

const MAX_PROJECT_BYTES: u64 = 32 * 1024 * 1024;

/// Resolve a chosen destination without following a final symlink during the atomic rename.
/// A project may only replace another .collage file, never one of its source photographs.
pub fn project_destination(path: &Path, project: &Project) -> Result<PathBuf> {
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("collage")) {
        bail!("项目文件必须使用 .collage 扩展名");
    }
    let parent = path.parent().context("无效的项目路径")?.canonicalize()?;
    let result = parent.join(path.file_name().context("无效的项目名称")?);
    if fs::symlink_metadata(&result).is_ok_and(|m| m.file_type().is_symlink()) {
        bail!("不能将项目保存到符号链接，请选择普通文件");
    }
    for asset in project.assets.values() {
        let source = Path::new(&asset.original_path);
        if source == result || source.canonicalize().is_ok_and(|p| p == result) {
            bail!("不能覆盖原始照片");
        }
    }
    Ok(result)
}

pub fn save(project: &Project, path: &Path) -> Result<()> {
    validate_project(project)?;
    let path = project_destination(path, project)?;
    let bytes = serde_json::to_vec_pretty(project)?;
    if bytes.len() as u64 > MAX_PROJECT_BYTES { bail!("项目文件超过 32 MB 上限"); }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|error| error.error).context("保存项目失败，原项目保持不变")?;
    sync_parent(&path);
    Ok(())
}

pub fn load(path: &Path) -> Result<Project> {
    let mut file = File::open(path).context("无法打开项目文件")?;
    if file.metadata()?.len() > MAX_PROJECT_BYTES { bail!("项目文件超过 32 MB 上限"); }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file).take(MAX_PROJECT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROJECT_BYTES { bail!("项目文件超过 32 MB 上限"); }
    let mut project: Project = serde_json::from_slice(&bytes).context("项目格式无效或需要更新版本的应用")?;
    // Portable project files may refer to originals relative to the project folder.
    let parent = path.parent().context("项目没有父目录")?.canonicalize()?;
    for asset in project.assets.values_mut() {
        if Path::new(&asset.original_path).is_relative() {
            asset.original_path = parent.join(&asset.original_path).to_string_lossy().to_string();
        }
    }
    validate_project(&project)?;
    Ok(project)
}

pub fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(file) = File::open(parent) { let _ = sync_export_file(&file); }
    }
}

fn unsupported_operation(error: &io::Error) -> bool {
    // Darwin distinguishes ENOTSUP (45 on exFAT) from EOPNOTSUPP (102).
    #[cfg(target_os = "macos")]
    if error.raw_os_error() == Some(rustix::io::Errno::NOTSUP.raw_os_error()) { return true; }
    error.kind() == io::ErrorKind::Unsupported
}

#[cfg(target_os = "macos")]
fn unsupported_full_sync(error: &io::Error) -> bool {
    unsupported_operation(error) || error.kind() == io::ErrorKind::InvalidInput
        || error.raw_os_error() == Some(rustix::io::Errno::NOTTY.raw_os_error())
}

fn sync_export_file(file: &File) -> io::Result<()> {
    let result = file.sync_all();
    #[cfg(target_os = "macos")]
    if let Err(ref error) = result {
        // std requests F_FULLFSYNC on macOS. A server or a removable drive
        // may support POSIX fsync without implementing that device command.
        if unsupported_full_sync(error) {
            return rustix::io::retry_on_intr(|| rustix::fs::fsync(file)).map_err(Into::into);
        }
    }
    result
}

struct VerifiedWriter<'a> {
    file: &'a mut File,
    expected: &'a mut blake3::Hasher,
}

impl Write for VerifiedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.file.write(bytes)?;
        self.expected.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> { self.file.flush() }
}

fn transfer(source: &mut impl Read, destination: &mut impl Write, cancel: &AtomicBool) -> io::Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { return Err(io::Error::other("导出已取消")); }
        let count = match source.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 { return Ok(total); }
        destination.write_all(&buffer[..count])?;
        total += count as u64;
    }
}

fn verified_readback(path: &Path, expected: &blake3::Hasher, cancel: &AtomicBool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    }
    let mut reopened = options.open(path)?;
    let metadata = reopened.metadata()?;
    if !metadata.is_file() || metadata.len() != expected.count() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "导出文件回读长度不匹配"));
    }
    let mut actual = blake3::Hasher::new();
    let mut bounded = Read::by_ref(&mut reopened).take(expected.count().saturating_add(1));
    transfer(&mut bounded, &mut actual, cancel)?;
    if actual.count() != expected.count() || actual.finalize() != expected.finalize() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "导出文件回读内容校验失败"));
    }
    Ok(reopened)
}

// Keep the fast path for volumes that acknowledge a sync. On macOS the sync
// passed here has already tried ordinary fsync when F_FULLFSYNC was unavailable.
// A driver rejecting both must pass a checked close and a full read-back.
fn finish_export_file(
    mut file: File, path: &Path, expected: &blake3::Hasher, cancel: &AtomicBool,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<File> {
    file.flush()?;
    match sync(&file) {
        Ok(()) => Ok(file),
        #[cfg(target_os = "macos")]
        Err(error) if unsupported_operation(&error) => {
            use std::os::fd::IntoRawFd;
            // SAFETY: ownership passes from File into close exactly once.
            // Never retry close, including when it reports a late write error.
            unsafe { rustix::io::try_close(file.into_raw_fd()) }?;
            verified_readback(path, expected, cancel)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn prepare_export_directory(path: &Path) -> Result<PathBuf> {
    let check = || -> io::Result<PathBuf> {
        let directory = path.canonicalize()?;
        if !fs::metadata(&directory)?.is_dir() { return Err(io::ErrorKind::NotADirectory.into()); }
        let (probe_path, mut probe) = export_temp(&directory)?;
        let mut expected = blake3::Hasher::new();
        VerifiedWriter { file: &mut probe, expected: &mut expected }.write_all(b"PicParty")?;
        drop(finish_export_file(probe, &probe_path, &expected, &AtomicBool::new(false), sync_export_file)?);
        probe_path.close()?;
        Ok(directory)
    };
    check().map_err(|error| {
        use io::ErrorKind::*;
        let hint = match error.kind() {
            PermissionDenied => "当前没有写入权限，请授权文件夹写入或另选位置",
            ReadOnlyFilesystem => "磁盘为只读，请选择可写的文件夹",
            StorageFull | QuotaExceeded => "磁盘空间或共享配额不足，请释放空间或另选位置",
            NotADirectory => "所选位置不是文件夹，请重新选择",
            NotFound | NotConnected | NetworkUnreachable | HostUnreachable | ConnectionReset
                | ConnectionAborted | TimedOut | NetworkDown => "文件夹或磁盘无法访问，请确认磁盘或共享已连接，或另选位置",
            _ => "无法在此文件夹创建并保存文件，请检查磁盘或共享连接，或另选位置",
        };
        anyhow::Error::new(error).context(format!("{hint}（{}）", path.display()))
    })
}

pub fn safe_prefix(value: &str) -> String {
    let cleaned: String = value.chars().filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')).take(100).collect();
    // Leave room for page numbers, watermark labels, extensions and collision
    // suffixes on destinations limiting a filename to 255 UTF-8 bytes.
    let cleaned = &cleaned[..cleaned.floor_char_boundary(230)];
    let cleaned = cleaned.trim().trim_matches('.').trim();
    if cleaned.is_empty() { return "拼图".into(); }
    let first = cleaned.split('.').next().unwrap_or(cleaned).trim_end().to_ascii_uppercase();
    let device = matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || first.strip_prefix("COM").or_else(|| first.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"));
    if device { format!("_{cleaned}") } else { cleaned.into() }
}

// Bind path first, file second. Rust drops local bindings in reverse order;
// WebDAV requires closing an open handle before it permits deleting its name.
fn export_temp(directory: &Path) -> io::Result<(tempfile::TempPath, File)> {
    let (file, path) = tempfile::Builder::new()
        .prefix("PicParty-tmp-").suffix(".tmp").rand_bytes(12)
        .tempfile_in(directory)?.into_parts();
    Ok((path, file))
}

/// Publish the encoded file exclusively. Use an atomic rename when supported.
pub fn write_export(directory: &Path, stem: &str, extension: &str, cancel: &AtomicBool, encode: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<PathBuf> {
    let (mut temp_path, mut file) = export_temp(directory).context("无法在目标文件夹创建临时文件")?;
    let mut expected = blake3::Hasher::new();
    encode(&mut VerifiedWriter { file: &mut file, expected: &mut expected }).context("写入编码图像失败")?;
    let mut file = finish_export_file(file, &temp_path, &expected, cancel, sync_export_file)
        .context("无法同步或校验目标磁盘上的临时文件")?;
    let mut copy_only = false;
    for suffix in 0..10000 {
        crate::render::check_cancel(cancel)?;
        let name = if suffix == 0 { format!("{stem}.{extension}") } else { format!("{stem}-{suffix}.{extension}") };
        let destination = directory.join(name);
        if !copy_only {
            match temp_path.persist_noclobber(&destination) {
                Ok(_) => { sync_parent(&destination); return Ok(destination); }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    temp_path = error.path;
                    continue;
                }
                Err(error) if unsupported_operation(&error.error) => {
                    temp_path = error.path;
                    file.rewind()?;
                    copy_only = true;
                }
                Err(error) => return Err(error.error).with_context(|| format!("无法提交导出文件 {}", destination.display())),
            }
        }
        if copy_new_export(&mut file, &destination, &expected, cancel)? {
            sync_parent(&destination);
            return Ok(destination);
        }
    }
    bail!("文件名重复过多，请选择其他导出前缀")
}

// exFAT and some shares implement neither exclusive rename nor hard links.
// Create exclusively and write through the claimed handle. An exists() check
// followed by an ordinary rename could overwrite a concurrently created file.
fn copy_new_export(source: &mut impl Read, destination: &Path, expected: &blake3::Hasher, cancel: &AtomicBool) -> Result<bool> {
    // Some SMB servers emulate symlinks with ordinary backing files and can
    // open one despite O_EXCL. Skip any existing entry, including a broken
    // link. Exclusive create below still protects the interval after lookup.
    match fs::symlink_metadata(destination) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("无法检查导出文件名 {}", destination.display())),
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(target_os = "macos")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut file = match options.open(destination) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        #[cfg(target_os = "macos")]
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("无法创建导出文件 {}", destination.display())),
    };
    if !fs::symlink_metadata(destination)?.is_file() { return Ok(false); }
    let mut written = blake3::Hasher::new();
    let copied = transfer(source, &mut VerifiedWriter { file: &mut file, expected: &mut written }, cancel)
        .context("复制已编码的图像失败");
    // FAT allocates the final inode number on the first data write. Capture
    // the handle's identity after copying (including a partial/failed copy)
    // and before closing it for WebDAV or read-back verification.
    let owned = file.metadata();
    let result = (|| -> Result<()> {
        let bytes = copied?;
        if bytes != expected.count() { bail!("复制字节数与已编码图像不符"); }
        if written.finalize() != expected.finalize() { bail!("复制内容与已编码图像不符"); }
        drop(finish_export_file(file, destination, expected, cancel, sync_export_file)
            .context("无法同步或校验目标磁盘上的导出文件")?);
        crate::render::check_cancel(cancel)
    })();
    if let Err(error) = result {
        if let Err(cleanup) = remove_incomplete_export(owned, &written, destination) {
            if cleanup.kind() != io::ErrorKind::NotFound {
                return Err(error).context(format!("无法清理未完成的文件 {}（{}）", destination.display(), cleanup));
            }
        }
        return Err(error).with_context(|| format!("保存 {} 失败", destination.display()));
    }
    Ok(true)
}

fn remove_incomplete_export(owned: io::Result<fs::Metadata>, written: &blake3::Hasher, destination: &Path) -> io::Result<()> {
    // If another client replaced the name while writing, preserve its file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let open = owned?;
        let named = fs::symlink_metadata(destination)?;
        if !named.is_file() || open.ino() == 0 || named.ino() != open.ino() || named.dev() != open.dev() || named.len() != open.len() {
            return Err(io::Error::other("无法确认文件仍属于本次导出"));
        }
    }
    #[cfg(not(unix))]
    let _ = owned;
    // Some SMB servers synthesize identical inode numbers for different
    // files at the same path. Check our accepted bytes before removing it.
    drop(verified_readback(destination, written, &AtomicBool::new(false))?);
    fs::remove_file(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_never_clobbers_original_or_previous_output() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("照片-01.png");
        fs::write(&original, b"original pixels").unwrap();
        let output = write_export(dir.path(), "照片-01", "png", &AtomicBool::new(false),
            |file| Ok(file.write_all(b"exported pixels")?)).unwrap();
        assert_eq!(fs::read(original).unwrap(), b"original pixels");
        assert_eq!(output.file_name().unwrap(), "照片-01-1.png");
        assert_eq!(fs::read(output).unwrap(), b"exported pixels");
    }

    #[test]
    fn export_prefix_cannot_escape_output_directory() {
        assert_eq!(safe_prefix("../../../../"), "拼图");
        assert_eq!(safe_prefix("日记/旅行:2026"), "日记旅行2026");
        assert_eq!(safe_prefix("con.旅行"), "_con.旅行");
        assert_eq!(safe_prefix("lpt9"), "_lpt9");
        assert_eq!(safe_prefix("CONCERT.夏季"), "CONCERT.夏季");
        let prefix = safe_prefix(&"摄影📷".repeat(40));
        assert!(prefix.len() <= 230);
        assert!("摄影📷".repeat(40).starts_with(&prefix));
    }

    #[test]
    fn directory_preflight_cleans_probe_and_never_creates_a_missing_mount() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(prepare_export_directory(dir.path()).unwrap(), dir.path().canonicalize().unwrap());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let missing = dir.path().join("offline");
        assert!(prepare_export_directory(&missing).is_err());
        assert!(!missing.exists());
        let regular = dir.path().join("photo.jpg");
        fs::write(&regular, b"original").unwrap();
        assert!(prepare_export_directory(&regular).unwrap_err().to_string().contains("不是文件夹"));
        assert_eq!(fs::read(regular).unwrap(), b"original");
    }

    #[test]
    fn portable_commit_writes_all_chunks_and_leaves_existing_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("拼图-03.jpg");
        let cancel = AtomicBool::new(false);
        let bytes: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
        let mut expected = blake3::Hasher::new();
        expected.update(&bytes);
        assert!(copy_new_export(&mut bytes.as_slice(), &path, &expected, &cancel).unwrap());
        let mut other = b"other".as_slice();
        assert!(!copy_new_export(&mut other, &path, &expected, &cancel).unwrap());
        assert_eq!(other, b"other", "a collision must leave the staged source unread");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let truncated = dir.path().join("truncated.jpg");
        let mut short = &bytes[..bytes.len() - 1];
        assert!(copy_new_export(&mut short, &truncated, &expected, &cancel).is_err());
        assert!(!truncated.exists());
    }

    #[test]
    fn portable_commit_removes_only_its_partial_file_on_error_or_cancel() {
        struct InterruptRead<'a> { first: bool, cancel: Option<&'a AtomicBool> }
        impl Read for InterruptRead<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.first { return Err(io::Error::other("读取中断")); }
                self.first = false;
                buffer[0] = 123;
                if let Some(cancel) = self.cancel { cancel.store(true, std::sync::atomic::Ordering::Relaxed); }
                Ok(1)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial.png");
        let existing = dir.path().join("original.jpg");
        fs::write(&existing, b"original").unwrap();
        for cancel_during_read in [false, true] {
            let cancel = AtomicBool::new(false);
            let mut source = InterruptRead { first: true, cancel: cancel_during_read.then_some(&cancel) };
            assert!(copy_new_export(&mut source, &path, &blake3::Hasher::new(), &cancel).is_err());
            assert!(!path.exists());
            assert_eq!(fs::read(&existing).unwrap(), b"original");
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_a_replacement_and_exclusive_copy_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("照片.png");
        let mut open = File::create_new(&path).unwrap();
        open.write_all(b"owned").unwrap();
        open.flush().unwrap();
        let original = dir.path().join("原图.png");
        fs::write(&original, b"original").unwrap();
        let owned = open.metadata();
        match fs::remove_file(&path) {
            Ok(()) => {
                fs::write(&path, b"other").unwrap();
                drop(open);
                let mut written = blake3::Hasher::new();
                written.update(b"owned");
                assert!(remove_incomplete_export(owned, &written, &path).is_err());
                assert_eq!(fs::read(&path).unwrap(), b"other");
            }
            Err(error) if error.kind() == io::ErrorKind::ResourceBusy || unsupported_operation(&error) => {
                // WebDAV prevents another client replacing this open name.
                drop(open);
                assert_eq!(fs::read(&path).unwrap(), b"owned");
            }
            Err(error) => panic!("remove open file: {error}"),
        }
        let collision = |target: &Path| {
            assert!(!copy_new_export(&mut b"export".as_slice(), target, &blake3::Hasher::new(), &AtomicBool::new(false)).unwrap());
        };
        collision(&path);
        let link = dir.path().join("linked.png");
        match std::os::unix::fs::symlink(&original, &link) {
            Ok(()) => { collision(&link); assert!(link.is_symlink()); }
            Err(error) if unsupported_operation(&error) => assert!(!link.exists()),
            Err(error) => panic!("create symlink: {error}"),
        }
        collision(&original);
        assert_eq!(fs::read(original).unwrap(), b"original");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn recognizes_both_macos_unsupported_operation_codes_only() {
        use rustix::io::Errno;
        for code in [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS] {
            assert!(unsupported_operation(&io::Error::from(code)));
        }
        for code in [Errno::NOSPC, Errno::PERM, Errno::IO, Errno::ROFS] {
            assert!(!unsupported_operation(&io::Error::from(code)));
            assert!(!unsupported_full_sync(&io::Error::from(code)));
        }
        assert!(unsupported_full_sync(&io::Error::from(Errno::NOTTY)));
        assert!(unsupported_full_sync(&io::Error::from(Errno::INVAL)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unsupported_sync_needs_a_successful_close_and_exact_content_readback() {
        use std::os::unix::fs::FileExt;
        use rustix::io::Errno;
        let directory = tempfile::tempdir().unwrap();
        let bytes = vec![23; 195_000];
        let mut expected = blake3::Hasher::new();
        expected.update(&bytes);
        let cancel = AtomicBool::new(false);
        for fault in ["none", "truncate", "corrupt", "full", "io"] {
            let (path, mut file) = export_temp(directory.path()).unwrap();
            file.write_all(&bytes).unwrap();
            let result = finish_export_file(file, &path, &expected, &cancel, |file| {
                match fault {
                    "truncate" => file.set_len(128)?,
                    "corrupt" => { file.write_all_at(&[43], 140_003)?; },
                    "full" => return Err(Errno::NOSPC.into()),
                    "io" => return Err(Errno::IO.into()),
                    _ => {}
                }
                Err(Errno::NOTSUP.into())
            });
            match fault {
                "none" => {
                    let mut reopened = result.unwrap();
                    reopened.rewind().unwrap();
                    let mut actual = vec![];
                    reopened.read_to_end(&mut actual).unwrap();
                    assert_eq!(actual, bytes);
                }
                "truncate" | "corrupt" => assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData),
                "full" => assert_eq!(result.unwrap_err().raw_os_error(), Some(Errno::NOSPC.raw_os_error())),
                "io" => assert_eq!(result.unwrap_err().raw_os_error(), Some(Errno::IO.raw_os_error())),
                _ => unreachable!(),
            }
        }
    }
}
