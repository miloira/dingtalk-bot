//! dws 的密钥存储。
//!
//! 移植自 `internal/keychain/keychain_windows.go`：每个 account 的明文用 DPAPI（当前用户）加密，
//! 存在 `HKCU\Software\DwsCli\keychain\dws-cli` 下：
//! - 值名 = base64url_nopad(account)
//! - 值 = REG_SZ，内容为 base64std(CryptProtectData(明文, entropy = "dws-cli\0" + account))
//!
//! 与 dws 读写同一处，所以 dws 登录后 dingtalk-bot 能直接用，dingtalk-bot 刷新后 dws 也能继续用。
//!
//! 非 Windows 平台没有 DPAPI：退化为 `<configDir>/dingtalk-bot-keychain/` 下的明文文件（仅供开发调试）。

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use sha2::{Digest, Sha256};

pub const SERVICE: &str = "dws-cli";
/// 全局（当前 profile）token 槽位。
pub const ACCOUNT_GLOBAL: &str = "auth-token";

/// 组织镜像槽位 `auth-token:<corpId>`。
pub fn account_corp(corp_id: &str) -> String {
    format!("auth-token:{}", corp_id.trim())
}

/// 身份槽位 `auth-token:id:<sha256hex(corpId \0 userId)>`。
pub fn account_identity(corp_id: &str, user_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(corp_id.trim().as_bytes());
    h.update([0u8]);
    h.update(user_id.trim().as_bytes());
    format!("auth-token:id:{}", hex::encode(h.finalize()))
}

fn safe(s: &str) -> String {
    s.replace('\\', "_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 注册表子键路径（含 `DWS_KEYCHAIN_DIR` 命名空间后缀）。
pub fn registry_key_path() -> String {
    let mut p = format!("Software\\DwsCli\\keychain\\{}", safe(SERVICE));
    if let Ok(dir) = std::env::var("DWS_KEYCHAIN_DIR") {
        if !dir.trim().is_empty() {
            p.push_str(&namespace_suffix(&dir));
        }
    }
    p
}

fn namespace_suffix(dir: &str) -> String {
    let abs = std::path::absolute(dir.trim()).unwrap_or_else(|_| PathBuf::from(dir.trim()));
    let s = abs.to_string_lossy().to_lowercase();
    let digest = Sha256::digest(s.as_bytes());
    format!("\\dir-{}", hex::encode(&digest[..16]))
}

/// 值名：base64url（无填充）。
pub fn value_name(account: &str) -> String {
    URL_SAFE_NO_PAD.encode(account.as_bytes())
}

fn entropy(account: &str) -> Vec<u8> {
    let mut e = SERVICE.as_bytes().to_vec();
    e.push(0);
    e.extend_from_slice(account.as_bytes());
    e
}

/// 读取一个 account 的明文；不存在返回 `Ok(None)`。
pub fn get(config_dir: &Path, account: &str) -> Result<Option<String>> {
    imp::get(config_dir, account)
}

/// 写入一个 account 的明文。
pub fn set(config_dir: &Path, account: &str, plaintext: &str) -> Result<()> {
    imp::set(config_dir, account, plaintext)
}

/// 删除一个 account（不存在不报错）。
pub fn delete(config_dir: &Path, account: &str) -> Result<()> {
    imp::delete(config_dir, account)
}

/// 列出全部 account 名。
pub fn list(config_dir: &Path) -> Result<Vec<String>> {
    imp::list(config_dir)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    fn open(write: bool) -> std::io::Result<RegKey> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if write {
            hkcu.create_subkey(registry_key_path()).map(|(k, _)| k)
        } else {
            hkcu.open_subkey_with_flags(registry_key_path(), KEY_READ)
        }
    }

    pub fn get(_cfg: &Path, account: &str) -> Result<Option<String>> {
        let key = match open(false) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow!("打开 dws 密钥注册表失败: {e}")),
        };
        let raw: String = match key.get_value(value_name(account)) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow!("读取 dws 密钥失败: {e}")),
        };
        if raw.trim().is_empty() {
            return Err(anyhow!("dws 密钥 {account} 为空"));
        }
        let blob = STANDARD
            .decode(raw.trim())
            .map_err(|e| anyhow!("dws 密钥 {account} 不是合法 base64: {e}"))?;
        let plain = dpapi::unprotect(&blob, &entropy(account))?;
        Ok(Some(
            String::from_utf8(plain).map_err(|_| anyhow!("dws 密钥 {account} 不是 UTF-8"))?,
        ))
    }

    pub fn set(_cfg: &Path, account: &str, plaintext: &str) -> Result<()> {
        let blob = dpapi::protect(plaintext.as_bytes(), &entropy(account))?;
        let key = open(true).map_err(|e| anyhow!("创建 dws 密钥注册表失败: {e}"))?;
        key.set_value(value_name(account), &STANDARD.encode(blob))
            .map_err(|e| anyhow!("写入 dws 密钥失败: {e}"))
    }

    pub fn delete(_cfg: &Path, account: &str) -> Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = match hkcu.open_subkey_with_flags(registry_key_path(), KEY_READ | KEY_WRITE) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow!("打开 dws 密钥注册表失败: {e}")),
        };
        match key.delete_value(value_name(account)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow!("删除 dws 密钥失败: {e}")),
        }
    }

    pub fn list(_cfg: &Path) -> Result<Vec<String>> {
        let key = match open(false) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(anyhow!("打开 dws 密钥注册表失败: {e}")),
        };
        Ok(key
            .enum_values()
            .filter_map(|r| r.ok())
            .filter_map(|(name, _)| URL_SAFE_NO_PAD.decode(name.as_bytes()).ok())
            .filter_map(|b| String::from_utf8(b).ok())
            .collect())
    }
}

/// Windows DPAPI（当前用户范围，`CRYPTPROTECT_UI_FORBIDDEN`）。
#[cfg(windows)]
pub mod dpapi {
    use anyhow::{anyhow, Result};
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        v
    }

    pub fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: 输入缓冲在调用期间有效；输出由 DPAPI 分配，用 LocalFree 释放。
        unsafe {
            let ok = CryptProtectData(
                &input,
                std::ptr::null(),
                &ent,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            );
            if ok == 0 {
                return Err(anyhow!("CryptProtectData 失败: {}", GetLastError()));
            }
            Ok(take(out))
        }
    }

    pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: 同 protect。
        unsafe {
            let ok = CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                &ent,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            );
            if ok == 0 {
                return Err(anyhow!(
                    "CryptUnprotectData 失败（不是当前 Windows 用户写入的？）: {}",
                    GetLastError()
                ));
            }
            Ok(take(out))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    fn dir(cfg: &Path) -> PathBuf {
        cfg.join("ding-bot-keychain")
    }

    pub fn get(cfg: &Path, account: &str) -> Result<Option<String>> {
        match std::fs::read_to_string(dir(cfg).join(value_name(account))) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 明文 token：目录 0700、文件 0600，同机其他用户读不到（Unix）。
    pub fn set(cfg: &Path, account: &str, plaintext: &str) -> Result<()> {
        use std::io::Write;
        let d = dir(cfg);
        let mut db = std::fs::DirBuilder::new();
        db.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            db.mode(0o700);
            db.create(&d)?;
            // 目录可能早就以默认权限存在
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(not(unix))]
        db.create(&d)?;
        let path = d.join(value_name(account));
        let mut oo = std::fs::OpenOptions::new();
        oo.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            oo.mode(0o600);
            let mut f = oo.open(&path)?;
            // 已存在的文件不受 mode() 影响，显式收紧
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(plaintext.as_bytes())?;
        }
        #[cfg(not(unix))]
        oo.open(&path)?.write_all(plaintext.as_bytes())?;
        Ok(())
    }

    pub fn delete(cfg: &Path, account: &str) -> Result<()> {
        match std::fs::remove_file(dir(cfg).join(value_name(account))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn list(cfg: &Path) -> Result<Vec<String>> {
        let Ok(rd) = std::fs::read_dir(dir(cfg)) else {
            return Ok(vec![]);
        };
        Ok(rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                URL_SAFE_NO_PAD
                    .decode(e.file_name().to_string_lossy().as_bytes())
                    .ok()
            })
            .filter_map(|b| String::from_utf8(b).ok())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(value_name("auth-token"), "YXV0aC10b2tlbg");
        assert_eq!(account_corp(" ding1 "), "auth-token:ding1");
        let id = account_identity("c", "u");
        assert!(id.starts_with("auth-token:id:"));
        assert_eq!(id.len(), "auth-token:id:".len() + 64);
        assert_eq!(entropy("a"), b"dws-cli\0a".to_vec());
        assert_eq!(safe("dws-cli"), "dws-cli");
        assert_eq!(safe("a\\b c"), "a_b_c");
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_in_memory() {
        let blob = dpapi::protect(b"{\"x\":1}", b"dws-cli\0t").unwrap();
        assert_eq!(
            dpapi::unprotect(&blob, b"dws-cli\0t").unwrap(),
            b"{\"x\":1}"
        );
        assert!(dpapi::unprotect(&blob, b"dws-cli\0other").is_err());
    }
}
