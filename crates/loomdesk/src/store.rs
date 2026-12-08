use anyhow::{Context, Result, ensure};
use loomdesk_core::Identity;
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(65_537)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= 65_536, "file too large: {}", path.display());
    Ok(data)
}

fn publish(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)?;
    Ok(())
}

pub fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    publish(path, data)
        .with_context(|| format!("create {} (choose an unused filename)", path.display()))
}

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    use std::ptr::null;
    // Both APIs treat input as read-only and allocate the output using LocalAlloc.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("Windows user DPAPI");
    }
    // SAFETY: DPAPI returned this allocation and its byte length on success.
    let result = unsafe {
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    };
    Ok(result)
}

pub fn identity(dir: &Path) -> Result<Identity> {
    fs::create_dir_all(dir)?;
    let path = dir.join("device.dpapi");
    if !path.try_exists()? {
        let id = Identity::generate()?;
        let encrypted = dpapi(&serde_json::to_vec(&id)?, true)?;
        match publish(&path, &encrypted) {
            Ok(()) => return Ok(id),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    serde_json::from_slice(&dpapi(&read(&path)?, false)?)
        .context("read existing identity; use the Windows account that created it")
}

pub fn invitation_key(dir: &Path) -> Result<crypto_box::SecretKey> {
    let path = dir.join("invitations.dpapi");
    if !path.try_exists()? {
        let key = crypto_box::SecretKey::generate(&mut crypto_box::aead::OsRng);
        match publish(&path, &dpapi(&key.to_bytes(), true)?) {
            Ok(()) => return Ok(key),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let bytes = dpapi(&read(&path)?, false)?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid invitation key"))?;
    Ok(key.into())
}
