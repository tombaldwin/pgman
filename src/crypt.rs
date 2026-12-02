//! Encrypting a dump: an environment's `encrypt = "…"`, the operator's age
//! keys, and the KMS envelope. See `docs/design/masked-dumps.md`, section
//! 5.
//!
//! Every file of a dump but its plain header is encrypted with the stock
//! `age` crate to one post-quantum recipient (`age::pq`, ML-KEM-768 with
//! X25519):
//!
//! - `age:age1pq1…` — the operator's own key, made by `pgman key new` and
//!   kept in pgman's config directory (`keys/`, 0600). Restoring needs the
//!   matching identity there, or in `PGMAN_AGE_IDENTITY_FILE`.
//! - `kms:<key>` — a fresh identity for each dump, wrapped by AWS KMS with
//!   the header's fields as the encryption context and kept, wrapped, in
//!   the header. Restoring is a `kms:Decrypt`: an IAM decision and a
//!   CloudTrail line, gone with a leaver's access.
//! - `none` — the operator's explicit opt-out.
//!
//! Dumps made before 0.5.6 were encrypted to classic X25519 keys
//! (`age1…`), which a quantum computer could one day break; age 0.13
//! deprecates encrypting to them. pgman still opens those dumps, with the
//! old key in `keys/` or a KMS-wrapped one, but encrypts a new dump only
//! to a post-quantum key: `encrypt = "age:age1…"` with a classic key is
//! refused at the dump, saying how to make a new one.
//!
//! The encryption key is never the masking key, nor derived from it.
//! Secrets never reach `tracing` or an error message.

use age::secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// `encrypt = "…"` on an environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Encrypt {
    None,
    /// A post-quantum age recipient, `age1pq1…`.
    Age(String),
    /// A classic X25519 recipient, `age1…`: accepted so environments.toml
    /// still loads, refused when a dump would encrypt to it.
    Classic(String),
    /// A KMS key: an id, an `alias/…`, or an ARN.
    Kms(String),
}

/// Whether `r` has a classic X25519 recipient's shape: `age1` and 58
/// Bech32 characters, either case. Shape only, its checksum unchecked:
/// age no longer parses one without its deprecated encryption API, and
/// it decides only which refusal a dump gets, since pgman never encrypts
/// to one. Pure.
fn classic_recipient(r: &str) -> bool {
    const BECH32: &str = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let r = r.to_ascii_lowercase();
    r.len() == 62 && r.starts_with("age1") && r[4..].chars().all(|c| BECH32.contains(c))
}

/// Why a dump isn't encrypted to a classic key, and what to do. Pure.
pub fn classic_refusal(r: &str) -> String {
    format!(
        "encrypt = \"age:{}\" is a classic X25519 key, which a future quantum computer could \
         break: pgman encrypts new dumps only to post-quantum keys. Make one with `pgman key new \
         NAME` and put its age1pq1… public key in encrypt; keep the old key in pgman's keys/ \
         directory (`pgman key list` shows them) to open the dumps already made with it",
        short(r)
    )
}

/// `none`, `age:age1pq1…` (or a classic `age:age1…`, refused at the dump)
/// or `kms:<key>`, checked. Pure.
pub fn parse(s: &str) -> Result<Encrypt, String> {
    let s = s.trim();
    if s == "none" {
        return Ok(Encrypt::None);
    }
    if let Some(r) = s.strip_prefix("age:") {
        if classic_recipient(r) {
            return Ok(Encrypt::Classic(r.to_string()));
        }
        return r
            .parse::<age::pq::Recipient>()
            .map(|_| Encrypt::Age(r.to_string()))
            .map_err(|_| {
                format!(
                    "encrypt {:?}: not an age public key (age1pq1…); `pgman key new` makes one",
                    short(s)
                )
            });
    }
    if let Some(k) = s.strip_prefix("kms:") {
        if crate::aws_cli::plain_arg(k, ":/_-.", 2048) {
            return Ok(Encrypt::Kms(k.to_string()));
        }
        return Err(format!("encrypt {s:?}: not a KMS key id, alias/… or ARN"));
    }
    Err(format!(
        "encrypt {s:?}: give kms:<key id or alias/…>, age:<public key>, or none"
    ))
}

/// How a dump was encrypted, in its plain header. Holds no secret: a KMS
/// identity is there only wrapped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seal {
    /// `age` or `kms`.
    pub kind: String,
    /// The age recipient every file is encrypted to.
    pub recipient: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kms_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kms_region: Option<String>,
    /// The identity, wrapped by KMS, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped: Option<String>,
}

impl Seal {
    /// One line for a summary: what can open it. Pure.
    pub fn describe(&self) -> String {
        match (self.kind.as_str(), &self.kms_key) {
            ("kms", Some(k)) => format!("encrypted with KMS key {k}"),
            _ => format!("encrypted to age key {}", short(&self.recipient)),
        }
    }
}

impl Seal {
    /// For the journal: `kms:<key>` or `age:<public key>`. Pure.
    pub fn journal(&self) -> String {
        match (self.kind.as_str(), &self.kms_key) {
            ("kms", Some(k)) => format!("kms:{k}"),
            _ => format!("age:{}", self.recipient),
        }
    }
}

/// `age1pq1ab…wxyz`. Pure.
pub fn short(recipient: &str) -> String {
    let chars: Vec<char> = recipient.chars().collect();
    if chars.len() <= 16 {
        return recipient.to_string();
    }
    let head: String = chars[..9].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// A key that opens a dump: post-quantum, or a classic X25519 one kept to
/// open dumps made before 0.5.6.
#[derive(Clone)]
pub enum Key {
    Pq(age::pq::Identity),
    Classic(age::x25519::Identity),
}

impl Key {
    /// One line of an identity file, or a KMS-unwrapped key: either kind.
    fn parse(line: &str) -> Option<Key> {
        line.parse::<age::pq::Identity>()
            .map(Key::Pq)
            .or_else(|_| line.parse::<age::x25519::Identity>().map(Key::Classic))
            .ok()
    }

    /// The public key a file this opens was encrypted to.
    pub fn recipient(&self) -> String {
        match self {
            Key::Pq(id) => id.to_public().to_string(),
            Key::Classic(id) => id.to_public().to_string(),
        }
    }

    fn identity(&self) -> &dyn age::Identity {
        match self {
            Key::Pq(id) => id,
            Key::Classic(id) => id,
        }
    }
}

/// Runs `aws` with arguments and stdin; stdout back. [`crate::aws_cli`]'s
/// in pgman, a fake in tests.
pub type AwsRun<'a> = &'a dyn Fn(&[String], &[u8]) -> Result<String, String>;

/// The KMS encryption context, as the CLI takes it: JSON. Pure.
fn context_json(context: &BTreeMap<String, String>) -> String {
    serde_json::to_string(context).unwrap_or_default()
}

/// `aws kms encrypt …`, the plaintext on stdin. Pure.
pub fn kms_encrypt_args(
    key: &str,
    scope: &crate::aws_cli::AwsScope,
    context: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "kms",
        "encrypt",
        "--key-id",
        key,
        "--plaintext",
        "fileb:///dev/stdin",
        "--encryption-context",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(context_json(context));
    args.extend(["--query".to_string(), "CiphertextBlob".to_string()]);
    args.extend(scope.common_args("text"));
    args
}

/// `aws kms decrypt …`, the ciphertext on stdin. Pure.
pub fn kms_decrypt_args(
    key: &str,
    scope: &crate::aws_cli::AwsScope,
    context: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "kms",
        "decrypt",
        "--key-id",
        key,
        "--ciphertext-blob",
        "fileb:///dev/stdin",
        "--encryption-context",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.push(context_json(context));
    args.extend(["--query".to_string(), "Plaintext".to_string()]);
    args.extend(scope.common_args("text"));
    args
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// A new dump's seal under `enc`, and the recipient to encrypt to: `None`
/// for `none`. `context` is the header's fields, bound into a KMS wrap.
pub fn seal(
    enc: &Encrypt,
    scope: &crate::aws_cli::AwsScope,
    context: &BTreeMap<String, String>,
    aws: AwsRun,
) -> Result<Option<(Seal, age::pq::Recipient)>, String> {
    use base64::Engine;
    match enc {
        Encrypt::None => Ok(None),
        Encrypt::Classic(r) => Err(classic_refusal(r)),
        Encrypt::Age(r) => {
            let to = r
                .parse::<age::pq::Recipient>()
                .map_err(|_| format!("encrypt: {:?} is not an age public key", short(r)))?;
            Ok(Some((
                Seal {
                    kind: "age".into(),
                    recipient: r.clone(),
                    kms_key: None,
                    kms_region: None,
                    wrapped: None,
                },
                to,
            )))
        }
        Encrypt::Kms(key) => {
            scope.validate()?;
            let identity = age::pq::Identity::generate();
            let to = identity.to_public();
            let secret = identity.to_string();
            let out = aws(
                &kms_encrypt_args(key, scope, context),
                secret.expose_secret().as_bytes(),
            )
            .map_err(|e| format!("encrypting the dump's key with KMS: {e}"))?;
            let wrapped = out.trim().to_string();
            if wrapped.is_empty() || b64().decode(&wrapped).is_err() {
                return Err("KMS returned no ciphertext for the dump's key".into());
            }
            Ok(Some((
                Seal {
                    kind: "kms".into(),
                    recipient: to.to_string(),
                    kms_key: Some(key.clone()),
                    kms_region: scope.region.clone(),
                    wrapped: Some(wrapped),
                },
                to,
            )))
        }
    }
}

/// The identity that opens `seal`: the operator's key, or KMS's unwrap of
/// the dump's own, checked against the recipient the files were
/// encrypted to.
pub fn open(
    seal: &Seal,
    scope: &crate::aws_cli::AwsScope,
    context: &BTreeMap<String, String>,
    aws: AwsRun,
) -> Result<Key, String> {
    use base64::Engine;
    let identity = match seal.kind.as_str() {
        "age" => return find_identity(&seal.recipient),
        "kms" => {
            let key = seal.kms_key.as_deref().ok_or("the dump names no KMS key")?;
            // From the header, so checked as the setting is: never an option.
            if !crate::aws_cli::plain_arg(key, ":/_-.", 2048) {
                return Err(format!(
                    "the dump names a KMS key {key:?}: not a key id, alias or ARN"
                ));
            }
            let wrapped = seal
                .wrapped
                .as_deref()
                .ok_or("the dump holds no wrapped key")?;
            let blob = b64()
                .decode(wrapped)
                .map_err(|_| "the dump's wrapped key isn't base64".to_string())?;
            let mut scope = scope.clone();
            if scope.region.is_none() {
                scope.region = seal.kms_region.clone();
            }
            scope.validate()?;
            let out = aws(&kms_decrypt_args(key, &scope, context), &blob).map_err(|e| {
                format!(
                    "KMS wouldn't decrypt the dump's key (its header may have been edited): {e}"
                )
            })?;
            let plain = b64()
                .decode(out.trim())
                .map_err(|_| "KMS returned a key pgman can't read".to_string())?;
            let text = String::from_utf8(plain)
                .map_err(|_| "KMS returned a key pgman can't read".to_string())?;
            Key::parse(text.trim()).ok_or("KMS returned a key pgman can't read")?
        }
        other => {
            return Err(format!(
                "the dump is encrypted as {other:?}, which this pgman doesn't read"
            ))
        }
    };
    if identity.recipient() != seal.recipient {
        return Err("the key KMS returned doesn't open this dump".into());
    }
    Ok(identity)
}

/// Where the operator's age keys live.
pub fn keys_dir() -> PathBuf {
    crate::util::config_dir().join("keys")
}

/// Make a new age key named `name` in [`keys_dir`]: its identity file
/// (0600, the format `age -d -i` reads) and its public key, which goes in
/// `encrypt = "age:…"`.
pub fn new_key(name: &str) -> Result<(PathBuf, String), String> {
    if !crate::aws_cli::plain_arg(name, "_-.", 64) {
        return Err(format!(
            "key name {name:?}: letters, digits, '_', '-' and '.' only"
        ));
    }
    let dir = keys_dir();
    crate::util::ensure_private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.txt"));
    let identity = age::pq::Identity::generate();
    let public = identity.to_public().to_string();
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => {
            format!("{} exists: pgman doesn't replace a key", path.display())
        }
        _ => format!("{}: {e}", path.display()),
    })?;
    let secret = identity.to_string();
    writeln!(f, "# pgman dump key {name}\n# public key: {public}")
        .and_then(|_| writeln!(f, "{}", secret.expose_secret()))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((path, public))
}

/// The identities in an age identity file's text, of either kind: one
/// per line, `#` comments and blank lines skipped. Pure.
fn identities_in(text: &str) -> Vec<Key> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(Key::parse)
        .collect()
}

/// The operator's identity for `recipient`: from `PGMAN_AGE_IDENTITY_FILE`,
/// then each file in [`keys_dir`].
pub fn find_identity(recipient: &str) -> Result<Key, String> {
    let mut files: Vec<PathBuf> = std::env::var_os("PGMAN_AGE_IDENTITY_FILE")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Ok(entries) = std::fs::read_dir(keys_dir()) {
        let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        found.sort();
        files.extend(found);
    }
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        if let Some(id) = identities_in(&text)
            .into_iter()
            .find(|id| id.recipient() == recipient)
        {
            return Ok(id);
        }
    }
    Err(format!(
        "no key here opens this dump: it is encrypted to {}, and neither {} nor \
         PGMAN_AGE_IDENTITY_FILE holds its identity",
        short(recipient),
        keys_dir().display()
    ))
}

/// A file being written, encrypted when there's a recipient.
pub enum Sink {
    Plain(std::io::BufWriter<std::fs::File>),
    Sealed(age::stream::StreamWriter<std::io::BufWriter<std::fs::File>>),
}

impl Sink {
    /// Write to `file`, encrypted to `to` when given.
    pub fn new(file: std::fs::File, to: Option<&age::pq::Recipient>) -> std::io::Result<Sink> {
        let w = std::io::BufWriter::new(file);
        let Some(to) = to else {
            return Ok(Sink::Plain(w));
        };
        let enc = age::Encryptor::with_recipients(std::iter::once(to as &dyn age::Recipient))
            .map_err(std::io::Error::other)?;
        Ok(Sink::Sealed(enc.wrap_output(w)?))
    }

    /// Flush and close: an encrypted file isn't whole until this returns.
    pub fn finish(self) -> std::io::Result<()> {
        match self {
            Sink::Plain(mut w) => w.flush(),
            Sink::Sealed(w) => w.finish()?.flush(),
        }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Sink::Plain(w) => w.write(buf),
            Sink::Sealed(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Sink::Plain(w) => w.flush(),
            Sink::Sealed(w) => w.flush(),
        }
    }
}

/// Read `file`, decrypted with `key` when given.
pub fn source<'a, R: Read + Send + 'a>(
    file: R,
    key: Option<&Key>,
) -> std::io::Result<Box<dyn Read + Send + 'a>> {
    let r = std::io::BufReader::new(file);
    let Some(key) = key else {
        return Ok(Box::new(r));
    };
    let dec = age::Decryptor::new(r).map_err(std::io::Error::other)?;
    let read = dec
        .decrypt(std::iter::once(key.identity()))
        .map_err(std::io::Error::other)?;
    Ok(Box::new(read))
}

/// The whole of `path`, decrypted with `key` when given.
pub fn read_all(path: &Path, key: Option<&Key>) -> Result<Vec<u8>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    source(f, key)
        .and_then(|mut r| r.read_to_end(&mut out))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(out)
}

pub const KEY_USAGE: &str = "\
usage: pgman key new [NAME]
       pgman key list

The operator's age keys, which dumps are encrypted to where an
environment says encrypt = \"age:<public key>\". Kept in pgman's config
directory (keys/, 0600), in the format `age -d -i` reads.

  new     make a key (NAME defaults to `default`) and print its public key
  list    each key's name and public key";

/// `pgman key …`: what to print, or why not. Writes a key for `new`.
pub fn key_cli(args: &[String]) -> Result<String, String> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["new"] | ["new", _] => {
            let name = args.get(1).map(String::as_str).unwrap_or("default");
            let (path, public) = new_key(name)?;
            Ok(format!(
                "made key {name}: {}\n  public key {public}\n  use it: encrypt = \"age:{public}\" \
                 on an environment in environments.toml\n  keep a copy somewhere safe: a dump \
                 encrypted to it can't be opened without it",
                path.display()
            ))
        }
        ["list"] => {
            let mut out = Vec::new();
            if let Ok(entries) = std::fs::read_dir(keys_dir()) {
                let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                paths.sort();
                for p in paths {
                    let Ok(text) = std::fs::read_to_string(&p) else {
                        continue;
                    };
                    for id in identities_in(&text) {
                        let name = p.file_stem().and_then(|n| n.to_str()).unwrap_or("?");
                        let classic = match id {
                            Key::Pq(_) => "",
                            Key::Classic(_) => "  (classic: opens old dumps only)",
                        };
                        out.push(format!("{name:<16} {}{classic}", id.recipient()));
                    }
                }
            }
            if out.is_empty() {
                return Ok(format!(
                    "no keys in {}: `pgman key new` makes one",
                    keys_dir().display()
                ));
            }
            Ok(out.join("\n"))
        }
        _ => Err(KEY_USAGE.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A classic X25519 identity, as dumps before 0.5.6 were encrypted
    /// to: random bytes, made here, since age no longer generates one.
    /// tests/integration.rs makes one the same way, for a whole dump.
    fn classic() -> age::x25519::Identity {
        use std::hash::{BuildHasher, Hasher};
        let mut bytes = Vec::with_capacity(32);
        while bytes.len() < 32 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(bytes.len());
            bytes.extend_from_slice(&h.finish().to_le_bytes());
        }
        let hrp = bech32::Hrp::parse("AGE-SECRET-KEY-").unwrap();
        bech32::encode_upper::<bech32::Bech32>(hrp, &bytes[..32])
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn encrypt_settings_parse_and_refuse_what_isnt_a_key() {
        let r = age::pq::Identity::generate().to_public().to_string();
        assert_eq!(parse(&format!("age:{r}")), Ok(Encrypt::Age(r.clone())));
        // A classic key still loads, so environments.toml does; a dump
        // to it is refused, saying how to make a post-quantum one.
        let old = classic().to_public().to_string();
        assert!(classic_recipient(&old) && !classic_recipient(&r));
        assert!(classic_recipient(&old.to_ascii_uppercase()));
        assert_eq!(
            parse(&format!("age:{old}")),
            Ok(Encrypt::Classic(old.clone()))
        );
        let e = seal(
            &Encrypt::Classic(old.clone()),
            &crate::aws_cli::AwsScope::default(),
            &ctx(),
            &|_, _| panic!("aws must not run"),
        )
        .map(|_| ())
        .unwrap_err();
        assert!(
            e.contains("classic X25519") && e.contains("pgman key new") && e.contains("age1pq1"),
            "{e}"
        );
        assert_eq!(parse("none"), Ok(Encrypt::None));
        assert_eq!(
            parse("kms:alias/pgman-dumps"),
            Ok(Encrypt::Kms("alias/pgman-dumps".into()))
        );
        assert!(parse("kms:arn:aws:kms:eu-west-2:123456789012:key/abcd-1234").is_ok());
        for bad in [
            "age:age1nope",
            "age:age1pq1nope",
            "kms:--debug",
            "kms:",
            "aes:x",
            "",
            "kms:a b",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_written_sealed_reads_back_with_its_key_only() {
        let dir = std::env::temp_dir().join(format!("pgman-crypt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pq = age::pq::Identity::generate();
        let to = pq.to_public();
        let id = Key::Pq(pq);
        let path = dir.join("f");
        let mut s = Sink::new(std::fs::File::create(&path).unwrap(), Some(&to)).unwrap();
        s.write_all(b"rows of a copy").unwrap();
        s.finish().unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(b"age-encryption.org/v1"), "an age file");
        assert!(!raw.windows(4).any(|w| w == b"rows"), "no plaintext");
        assert_eq!(read_all(&path, Some(&id)).unwrap(), b"rows of a copy");
        let other = Key::Pq(age::pq::Identity::generate());
        assert!(read_all(&path, Some(&other)).is_err());
        assert!(read_all(&path, Some(&Key::Classic(classic()))).is_err());
        // Without a recipient it is the plain bytes.
        let plain = dir.join("p");
        let mut s = Sink::new(std::fs::File::create(&plain).unwrap(), None).unwrap();
        s.write_all(b"schema").unwrap();
        s.finish().unwrap();
        assert_eq!(read_all(&plain, None).unwrap(), b"schema");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn ctx() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("copy".to_string(), "c-1".to_string()),
            ("database".to_string(), "ledger".to_string()),
        ])
    }

    /// A KMS that "wraps" by reversing the bytes, and refuses a different
    /// encryption context.
    fn fake_kms(args: &[String], input: &[u8]) -> Result<String, String> {
        use base64::Engine;
        let at = args
            .iter()
            .position(|a| a == "--encryption-context")
            .unwrap();
        let context = &args[at + 1];
        let want = context_json(&ctx());
        match args[1].as_str() {
            "encrypt" => {
                let mut v = input.to_vec();
                v.reverse();
                v.extend_from_slice(context.as_bytes());
                Ok(b64().encode(v))
            }
            "decrypt" => {
                let mut v = input.to_vec();
                if !v.ends_with(want.as_bytes()) || context != &want {
                    return Err("InvalidCiphertextException".into());
                }
                v.truncate(v.len() - want.len());
                v.reverse();
                Ok(b64().encode(v))
            }
            _ => Err("unexpected".into()),
        }
    }

    #[test]
    fn a_kms_seal_wraps_a_fresh_key_and_opens_only_with_its_context() {
        let scope = crate::aws_cli::AwsScope {
            region: Some("eu-west-2".into()),
            ..Default::default()
        };
        let (seal, to) = seal(
            &Encrypt::Kms("alias/pgman-dumps".into()),
            &scope,
            &ctx(),
            &fake_kms,
        )
        .unwrap()
        .unwrap();
        assert_eq!(seal.kind, "kms");
        assert_eq!(seal.recipient, to.to_string());
        let header = serde_json::to_string(&seal).unwrap();
        assert!(
            !header.contains("AGE-SECRET-KEY"),
            "no secret in the header"
        );
        let id = open(
            &seal,
            &crate::aws_cli::AwsScope::default(),
            &ctx(),
            &fake_kms,
        )
        .unwrap();
        assert!(matches!(id, Key::Pq(_)));
        assert_eq!(id.recipient(), seal.recipient);
        // An edited header changes the context: KMS refuses.
        let mut edited = ctx();
        edited.insert("database".into(), "other".into());
        assert!(open(&seal, &scope, &edited, &fake_kms).is_err());
        // A key named in an edited header is never an option to the CLI.
        let mut forged = seal.clone();
        forged.kms_key = Some("--endpoint-url=https://elsewhere.example".into());
        let e = open(&forged, &scope, &ctx(), &|_, _| panic!("aws must not run"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.contains("not a key id"), "{e}");
        // A wrapped key that opens to another identity is refused.
        let mut swapped = seal.clone();
        swapped.recipient = age::pq::Identity::generate().to_public().to_string();
        assert!(open(&swapped, &scope, &ctx(), &fake_kms).is_err());
    }

    /// A KMS dump made before 0.5.6 wraps a classic key: it still opens.
    #[test]
    fn a_kms_dump_with_a_classic_key_still_opens() {
        let old = classic();
        let secret = old.to_string();
        let wrapped = fake_kms(
            &kms_encrypt_args("alias/pgman-dumps", &Default::default(), &ctx()),
            secret.expose_secret().as_bytes(),
        )
        .unwrap();
        let seal = Seal {
            kind: "kms".into(),
            recipient: old.to_public().to_string(),
            kms_key: Some("alias/pgman-dumps".into()),
            kms_region: Some("eu-west-2".into()),
            wrapped: Some(wrapped),
        };
        let id = open(&seal, &Default::default(), &ctx(), &fake_kms).unwrap();
        assert!(matches!(id, Key::Classic(_)));
        assert_eq!(id.recipient(), seal.recipient);
    }

    #[test]
    fn kms_arguments_put_the_secret_on_stdin_never_the_command_line() {
        let scope = crate::aws_cli::AwsScope::default();
        let a = kms_encrypt_args("alias/k", &scope, &ctx());
        assert_eq!(&a[..4], ["kms", "encrypt", "--key-id", "alias/k"]);
        assert!(a.contains(&"fileb:///dev/stdin".to_string()));
        assert!(a.contains(&r#"{"copy":"c-1","database":"ledger"}"#.to_string()));
        let d = kms_decrypt_args("alias/k", &scope, &ctx());
        assert_eq!(&d[..2], ["kms", "decrypt"]);
        assert!(d.contains(&"--ciphertext-blob".to_string()));
    }

    #[test]
    fn identities_are_found_by_their_public_key() {
        // A post-quantum key and a classic one kept for old dumps.
        let a = age::pq::Identity::generate();
        let b = classic();
        let text = format!(
            "# a comment\n\n{}\n{}\nnot a key\n",
            a.to_string().expose_secret(),
            b.to_string().expose_secret()
        );
        let found = identities_in(&text);
        assert_eq!(found.len(), 2);
        assert!(matches!(found[0], Key::Pq(_)) && matches!(found[1], Key::Classic(_)));
        assert_eq!(found[0].recipient(), a.to_public().to_string());
        assert_eq!(found[1].recipient(), b.to_public().to_string());
    }

    #[test]
    fn short_keeps_the_ends_of_a_public_key() {
        assert_eq!(short("age1abcdefghijklmnopqrstuvwxyz"), "age1abcde…wxyz");
        assert_eq!(short("age1short"), "age1short");
        let pq = age::pq::Identity::generate().to_public().to_string();
        let s = short(&pq);
        assert!(s.starts_with("age1pq1") && s.chars().count() == 14, "{s}");
    }
}
