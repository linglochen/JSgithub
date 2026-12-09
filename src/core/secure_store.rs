//! 本地配置安全存储：AES-256-CBC + SHA1 + MD5 完整性校验
//!
//! 设计目标：
//! - 程序自身的配置/备份/历史数据不再以明文 JSON/TXT 落盘；
//! - 写入沿用 `fileio::safe_write_bytes`，保留零残留、只读清理与原子替换能力；
//! - 读取兼容 v1.2 及更早版本的明文文件，首次保存时自动转为密文；
//! - 文件头携带 SHA1 与 MD5 双摘要，解密后同时校验，损坏或篡改时明确报错。
//!
//! 文件格式（小端无关，固定字节序）：
//! ```text
//! [0..4]   magic "JSG1"
//! [4]      格式版本 = 1
//! [5]      算法标记 = 1（AES-256-CBC / PKCS#7）
//! [6..22]  16 字节随机 IV
//! [22..42] 20 字节 SHA1(明文)
//! [42..58] 16 字节 MD5(明文)
//! [58..]   AES-256-CBC 密文
//! ```
//!
//! 说明：AES 密钥由程序内置材料派生，用于阻止配置文件被随意读取/篡改，
//! 不属于用户口令级别的机密保护；真正敏感的数据（如密码）不应仅依赖此层。

use crate::core::fileio;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::fs;
use std::path::Path;

const MAGIC: &[u8; 4] = b"JSG1";
const FORMAT_VERSION: u8 = 1;
const ALGO_AES256_CBC: u8 = 1;
const IV_LEN: usize = 16;
const SHA1_LEN: usize = 20;
const MD5_LEN: usize = 16;
const HEADER_LEN: usize = 4 + 1 + 1 + IV_LEN + SHA1_LEN + MD5_LEN;
const APP_SECRET: &[u8] = b"LanQiao.JSgithub.config-store.v1.3|AES-256-CBC|SHA1|MD5";

type Encryptor = cbc::Encryptor<aes::Aes256>;
type Decryptor = cbc::Decryptor<aes::Aes256>;

fn aes_key() -> [u8; 32] {
    use sha2::Sha256;
    let mut hasher = Sha256::new();
    hasher.update(APP_SECRET);
    hasher.update(b"|key-v1");
    hasher.finalize().into()
}

fn md5_of(data: &[u8]) -> [u8; MD5_LEN] {
    md5::Md5::digest(data).into()
}

fn sha1_of(data: &[u8]) -> [u8; SHA1_LEN] {
    Sha1::digest(data).into()
}

/// 加密任意明文字节，返回带完整文件头的密文。
pub fn encrypt_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut iv = [0u8; IV_LEN];
    getrandom::getrandom(&mut iv).map_err(|e| format!("生成配置加密 IV 失败：{e}"))?;
    let sha1 = sha1_of(plain);
    let md5 = md5_of(plain);

    let mut out = Vec::with_capacity(HEADER_LEN + plain.len() + 16);
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.push(ALGO_AES256_CBC);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&sha1);
    out.extend_from_slice(&md5);

    let key = aes_key();
    let cipher = Encryptor::new((&key).into(), (&iv).into());
    let ciphertext = cipher.encrypt_padded_vec_mut::<Pkcs7>(plain);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 判断一段字节是否为本模块写出的密文。
#[allow(dead_code)]
pub fn is_encrypted(data: &[u8]) -> bool {
    data.len() >= HEADER_LEN && data.starts_with(MAGIC)
}

/// 解密本模块文件；返回 `Ok(None)` 表示它是旧版明文（需要兼容读取）。
pub fn decrypt_bytes(data: &[u8]) -> Result<Option<Vec<u8>>, String> {
    if !data.starts_with(MAGIC) {
        return Ok(None);
    }
    if data.len() < HEADER_LEN {
        return Err("配置文件头不完整".to_string());
    }
    let version = data[4];
    let algo = data[5];
    if version != FORMAT_VERSION || algo != ALGO_AES256_CBC {
        return Err(format!("不支持的配置加密格式：v{version}/algo{algo}"));
    }
    let iv = &data[6..6 + IV_LEN];
    let expected_sha1 = &data[6 + IV_LEN..6 + IV_LEN + SHA1_LEN];
    let expected_md5 = &data[6 + IV_LEN + SHA1_LEN..HEADER_LEN];
    let ciphertext = &data[HEADER_LEN..];

    let key = aes_key();
    let cipher = Decryptor::new((&key).into(), iv.into());
    let plain = cipher
        .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        .map_err(|_| "配置解密失败：密钥不匹配或文件已损坏".to_string())?;

    if sha1_of(&plain) != expected_sha1 {
        return Err("配置 SHA1 完整性校验失败".to_string());
    }
    if md5_of(&plain) != expected_md5 {
        return Err("配置 MD5 完整性校验失败".to_string());
    }
    Ok(Some(plain))
}

/// 读取文件：密文自动解密，旧版明文原样返回。
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let data = fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    match decrypt_bytes(&data)? {
        Some(plain) => Ok(plain),
        None => Ok(data),
    }
}

pub fn read_string(path: &Path) -> Result<String, String> {
    let bytes = read_bytes(path)?;
    String::from_utf8(bytes).map_err(|e| format!("{} 不是有效 UTF-8：{e}", path.display()))
}

/// 以 AES-256-CBC 写入文件（自动创建父目录，并复用零残留安全写入）。
pub fn write_bytes(path: &Path, plain: &[u8], allow_inplace: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
    }
    let encrypted = encrypt_bytes(plain)?;
    fileio::safe_write_bytes(path, &encrypted, allow_inplace)
        .map(|_| ())
        .map_err(|e| format!("写入加密配置 {} 失败：{e}", path.display()))
}

pub fn write_string(path: &Path, text: &str) -> Result<(), String> {
    write_bytes(path, text.as_bytes(), true)
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = read_string(path)?;
    serde_json::from_str(&text).map_err(|e| format!("解析 {} 失败：{e}", path.display()))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write_string(path, &text)
}

/// 迁移旧文件：读取兼容明文，写出为密文；成功后删除旧文件（避免明文残留）。
pub fn migrate_file(src: &Path, dst: &Path) -> Result<bool, String> {
    if !src.is_file() {
        return Ok(false);
    }
    if src == dst {
        // 同一路径：读入后重新加密写回（旧明文升级为密文）。
        let data = read_bytes(src)?;
        write_bytes(dst, &data, true)?;
        return Ok(true);
    }
    if dst.exists() {
        return Ok(false);
    }
    let data = read_bytes(src)?;
    write_bytes(dst, &data, true)?;
    let _ = fileio::force_remove_file(src);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jsg_secure_store_{}_{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_encrypts_and_hides_plaintext() {
        let plain = br#"{"debug_logging":true,"note":"GitHub"}"#;
        let encrypted = encrypt_bytes(plain).unwrap();
        assert!(is_encrypted(&encrypted));
        assert!(!encrypted.windows(6).any(|w| w == b"GitHub"));
        let decrypted = decrypt_bytes(&encrypted).unwrap().unwrap();
        assert_eq!(decrypted, plain);
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let mut encrypted = encrypt_bytes(b"secret config").unwrap();
        let last = encrypted.len() - 1;
        encrypted[last] ^= 0x5A;
        assert!(decrypt_bytes(&encrypted).is_err());
    }

    #[test]
    fn legacy_plaintext_is_read_and_upgraded() {
        let dir = temp_dir("legacy");
        let path = dir.join("config.json");
        fs::write(&path, b"{\"test_timeout_secs\":2.0}").unwrap();
        assert_eq!(read_string(&path).unwrap(), "{\"test_timeout_secs\":2.0}");
        write_string(&path, "{\"test_timeout_secs\":2.0}").unwrap();
        let raw = fs::read(&path).unwrap();
        assert!(is_encrypted(&raw));
        assert_eq!(read_string(&path).unwrap(), "{\"test_timeout_secs\":2.0}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_roundtrip_and_integrity() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct Demo {
            name: String,
            port: u16,
        }
        let dir = temp_dir("json");
        let path = dir.join("backup.json");
        let demo = Demo {
            name: "GitHub".to_string(),
            port: 17890,
        };
        write_json(&path, &demo).unwrap();
        let loaded: Demo = read_json(&path).unwrap();
        assert_eq!(loaded, demo);
        let _ = fs::remove_dir_all(&dir);
    }
}
