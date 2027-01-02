use std::fmt;
use std::ops::BitOr;

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use md5::Md5;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::error::Error;
use crate::object::{Dict, Value, dict, get, name, string};
use crate::read::text_byte;

/// What a reader may do with a protected document that was opened without the owner password. Join permissions with `|`. A
/// PDF viewer may ignore them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permission(u32);

impl Permission {
    /// Print.
    pub const PRINT: Permission = Permission(1 << 2);
    /// Change the pages.
    pub const MODIFY: Permission = Permission(1 << 3);
    /// Copy text and pictures.
    pub const COPY: Permission = Permission(1 << 4);
    /// Add notes.
    pub const ANNOTATE: Permission = Permission(1 << 5);
    /// Fill in forms; not with RC4.
    pub const FILL_FORMS: Permission = Permission(1 << 8);
    /// Insert, turn and remove pages; not with RC4.
    pub const ASSEMBLE: Permission = Permission(1 << 10);
    /// Print in full quality; not with RC4.
    pub const PRINT_IN_FULL: Permission = Permission(1 << 11);

    /// All of them.
    pub(crate) const ALL: Permission = Permission(0xD3C);

    /// Whether all permissions of `other` are in it.
    pub fn contains(self, other: Permission) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Permission {
    type Output = Permission;

    fn bitor(self, other: Permission) -> Permission {
        Permission(self.0 | other.0)
    }
}

/// How a protected document is encrypted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cipher {
    /// The encryption of PDF 2.0. Viewers from about 2010 open it.
    #[default]
    Aes256,
    /// The 40-bit encryption of the first PDF versions. It is easy to break: use it only to match files that another
    /// program makes.
    Rc4,
}

/// How a document is encrypted. Make it with `..Protection::default()`, as it can get more fields.
///
/// Only the first 127 bytes of a password count with AES, and the first 32 with RC4. The letters are taken as they are
/// given, without the normalization (SASLprep) that PDF 2.0 asks for: a letter such as "ü" that is typed in another form of
/// Unicode may not open the file.
#[derive(Clone, Default)]
pub struct Protection {
    /// Opens the document. Without one everybody can open it, with the given permissions.
    pub user_password: String,
    /// Opens the document with all permissions. Empty makes a random one.
    pub owner_password: String,
    /// What a reader may do. The default allows only to read.
    pub permissions: Permission,
    /// AES-256 unless set.
    pub cipher: Cipher,
}

/// Without the passwords.
impl fmt::Debug for Protection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Protection")
            .field("permissions", &self.permissions)
            .field("cipher", &self.cipher)
            .finish_non_exhaustive()
    }
}

/// Encrypts the objects of a document.
pub(crate) struct Sealer {
    key: Key,
    /// The Encrypt dictionary.
    pub dict: Dict,
}

enum Key {
    Aes(Box<Aes256>),
    Rc4([u8; 5]),
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| Error::new(format!("no random numbers: {e}")))?;
    Ok(b)
}

const PASSWORD_FILL: [u8; 32] =
    *b"\x28\xBF\x4E\x5E\x4E\x75\x8A\x41\x64\x00\x4E\x56\xFF\xFA\x01\x08\
    \x2E\x2E\x00\xB6\xD0\x68\x3E\x80\x2F\x0C\xA9\xFE\x64\x53\x69\x7A";

#[expect(
    clippy::indexing_slicing,
    reason = "all indexes are bytes, and the keys are not empty"
)]
fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j.into());
    }
    let (mut i, mut j) = (0u8, 0u8);
    let mut next = |c: &u8| {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(i.into(), j.into());
        c ^ s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))]
    };
    data.iter().map(&mut next).collect()
}

/// A password as PDF 1 has it: 32 bytes, one for each character of Western Europe.
fn old_password(s: &[u8]) -> [u8; 32] {
    let latin = std::str::from_utf8(s)
        .ok()
        .and_then(|s| s.chars().map(|c| u8::try_from(c).ok()).collect());
    let password: Vec<u8> = latin.unwrap_or_else(|| s.to_vec());
    filled(&password)
}

fn filled(password: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    for (to, c) in out.iter_mut().zip(password.iter().chain(&PASSWORD_FILL)) {
        *to = *c;
    }
    out
}

fn md5_of(parts: &[&[u8]]) -> [u8; 16] {
    let mut h = Md5::new();
    for part in parts {
        h.update(part);
    }
    h.finalize().into()
}

/// The first five bytes of a hash, which are a key of 40 bits.
fn short([a, b, c, d, e, ..]: [u8; 16]) -> [u8; 5] {
    [a, b, c, d, e]
}

/// CBC, without padding: the length of the data is a multiple of 16.
fn cbc(
    cipher: &impl BlockCipherEncrypt<BlockSize = aes::cipher::consts::U16>,
    mut last: [u8; 16],
    data: &mut [u8],
) {
    for part in data.as_chunks_mut::<16>().0 {
        for (c, before) in part.iter_mut().zip(last) {
            *c ^= before;
        }
        let mut block = Array::from(*part);
        cipher.encrypt_block(&mut block);
        last = block.into();
        *part = last;
    }
}

/// Undoes [`cbc`].
fn undo_cbc(
    cipher: &impl BlockCipherDecrypt<BlockSize = aes::cipher::consts::U16>,
    mut last: [u8; 16],
    data: &mut [u8],
) {
    for part in data.as_chunks_mut::<16>().0 {
        let sealed = *part;
        let mut block = Array::from(sealed);
        cipher.decrypt_block(&mut block);
        *part = block.into();
        for (c, before) in part.iter_mut().zip(last) {
            *c ^= before;
        }
        last = sealed;
    }
}

/// Algorithm 2.B of PDF 2.0. `u` is the U value for an owner password, else empty.
fn hash256(password: &[u8], salt: &[u8], u: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    for part in [password, salt, u] {
        h.update(part);
    }
    let mut k = [0; 64];
    let mut size = 32;
    let set = |k: &mut [u8; 64], hash: &[u8]| {
        for (to, c) in k.iter_mut().zip(hash) {
            *to = *c;
        }
        hash.len()
    };
    set(&mut k, &h.finalize());
    let mut round = 0;
    loop {
        let (mut key, mut iv) = ([0; 16], [0; 16]);
        for (to, c) in key.iter_mut().chain(&mut iv).zip(&k) {
            *to = *c;
        }
        let mut e = [password, k.get(..size).unwrap_or_default(), u]
            .concat()
            .repeat(64);
        cbc(&Aes128::new(&key.into()), iv, &mut e);
        size = match e.iter().take(16).map(|c| u32::from(*c)).sum::<u32>() % 3 {
            0 => set(&mut k, &Sha256::digest(&e)),
            1 => set(&mut k, &Sha384::digest(&e)),
            _ => set(&mut k, &Sha512::digest(&e)),
        };
        if round >= 63 && e.last().is_none_or(|last| i32::from(*last) <= round - 31) {
            let mut out = [0; 32];
            for (to, c) in out.iter_mut().zip(k) {
                *to = c;
            }
            return out;
        }
        round += 1;
    }
}

/// The permissions as a signed number of 32 bits.
fn signed(permissions: u32) -> Value {
    Value::Int((permissions as i32).into())
}

impl Sealer {
    /// `id` is that of the document.
    pub fn new(p: &Protection, id: &[u8]) -> Result<Sealer, Error> {
        let random_owner = random::<32>()?;
        let owner = if p.owner_password.is_empty() {
            &random_owner
        } else {
            p.owner_password.as_bytes()
        };
        match p.cipher {
            Cipher::Rc4 => Ok(Sealer::rc4(p, owner, id)),
            Cipher::Aes256 => Sealer::aes(p, owner),
        }
    }

    pub fn is_rc4(&self) -> bool {
        matches!(self.key, Key::Rc4(_))
    }

    fn rc4(p: &Protection, owner: &[u8], id: &[u8]) -> Sealer {
        let (owner, user) = (
            old_password(owner),
            old_password(p.user_password.as_bytes()),
        );
        let permissions = p.permissions.0 & 0x3C | 0xFFFF_FFC0;
        let o = rc4(&short(md5_of(&[&owner])), &user);
        let key = short(md5_of(&[&user, &o, &permissions.to_le_bytes(), id]));
        let dict = dict([
            ("Filter", name("Standard")),
            ("V", Value::Int(1)),
            ("R", Value::Int(2)),
            ("P", signed(permissions)),
            ("O", string(o)),
            ("U", string(rc4(&key, &PASSWORD_FILL))),
        ]);
        Sealer {
            key: Key::Rc4(key),
            dict,
        }
    }

    fn aes(p: &Protection, owner: &[u8]) -> Result<Sealer, Error> {
        let key = random::<32>()?;
        let most = |password: &[u8]| password.get(..127).unwrap_or(password).to_vec();
        // what checks a password, and the key that is wrapped with it
        let entry = |password: &[u8], u: &[u8]| -> Result<(Vec<u8>, Vec<u8>), Error> {
            let (check, wrap) = (random::<8>()?, random::<8>()?);
            let mut wrapped = key.to_vec();
            cbc(
                &Aes256::new(&hash256(password, &wrap, u).into()),
                [0; 16],
                &mut wrapped,
            );
            Ok((
                [&hash256(password, &check, u)[..], &check, &wrap].concat(),
                wrapped,
            ))
        };
        let (u, ue) = entry(&most(p.user_password.as_bytes()), &[])?;
        let (o, oe) = entry(&most(owner), &u)?;
        // Reading the text aloud is always allowed, as PDF 2.0 wants.
        let permissions = p.permissions.0 & 0xD3C | 0xFFFF_F2C0;
        let mut block = [
            &permissions.to_le_bytes()[..],
            b"\xFF\xFF\xFF\xFFTadb",
            &random::<4>()?,
        ]
        .concat();
        let cipher = Aes256::new(&key.into());
        cbc(&cipher, [0; 16], &mut block); // one block: CBC with a zero vector is ECB
        let filter = [
            ("CFM", name("AESV3")),
            ("AuthEvent", name("DocOpen")),
            ("Length", Value::Int(32)),
        ];
        let dict = dict([
            ("Filter", name("Standard")),
            ("V", Value::Int(5)),
            ("R", Value::Int(6)),
            ("Length", Value::Int(256)),
            ("P", signed(permissions)),
            ("U", string(u)),
            ("UE", string(ue)),
            ("O", string(o)),
            ("OE", string(oe)),
            ("Perms", string(block)),
            ("CF", dict([("StdCF", dict(filter).into())]).into()),
            ("StmF", name("StdCF")),
            ("StrF", name("StdCF")),
        ]);
        Ok(Sealer {
            key: Key::Aes(Box::new(cipher)),
            dict,
        })
    }

    /// Encrypts a string or a stream of object `n`.
    pub fn seal(&self, n: usize, data: &[u8]) -> Result<Vec<u8>, Error> {
        match &self.key {
            Key::Rc4(key) => {
                let [a, b, c, ..] = n.to_le_bytes();
                let hash = md5_of(&[key, &[a, b, c, 0, 0]]);
                Ok(rc4(hash.get(..10).unwrap_or(&hash), data))
            }
            Key::Aes(cipher) => {
                let iv = random::<16>()?;
                let padding = 16 - data.len() % 16;
                let mut out = Vec::with_capacity(16 + data.len() + padding);
                out.extend(iv);
                out.extend_from_slice(data);
                out.resize(out.len() + padding, padding as u8);
                if let Some(text) = out.get_mut(16..) {
                    cbc(cipher.as_ref(), iv, text);
                }
                Ok(out)
            }
        }
    }
}

/// How strings or streams of a source are encrypted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Method {
    Plain,
    Rc4,
    Aes128,
    Aes256,
}

/// Undoes the encryption of a source.
pub(crate) struct Opener {
    key: Vec<u8>,
    pub strings: Method,
    pub streams: Method,
    /// The entry CF: what a stream can choose by name.
    filters: Dict,
    version: i64,
    /// The streams with metadata are not encrypted.
    pub plain_metadata: bool,
    pub permissions: Permission,
}

fn first<const N: usize>(v: &[u8]) -> Option<&[u8; N]> {
    v.first_chunk()
}

/// The encryption that an entry of CF describes.
fn method_of(filters: &Dict, version: i64, filter: &Value) -> Result<Method, Error> {
    if matches!(filter, Value::Null) || *filter == name("Identity") {
        return Ok(Method::Plain);
    }
    let Value::Name(filter) = filter else {
        return Err(Error::damaged("the encryption of the file is damaged"));
    };
    let Some(Value::Dict(filter)) = filters.get(filter) else {
        return Err(Error::damaged("the encryption of a stream is missing"));
    };
    match (get(filter, "CFM"), version) {
        (Value::Null, _) => Ok(Method::Plain),
        (Value::Name(m), _) if m == b"None" => Ok(Method::Plain),
        (Value::Name(m), 4) if m == b"V2" => Ok(Method::Rc4),
        (Value::Name(m), 4) if m == b"AESV2" => Ok(Method::Aes128),
        (Value::Name(m), 5) if m == b"AESV3" => Ok(Method::Aes256),
        _ => Err(Error::unsupported(
            "the encryption of the file is not supported",
        )),
    }
}

impl Opener {
    /// Checks the password. `d` is the Encrypt dictionary and `id` the first ID of the file.
    pub fn new(d: &Dict, id: &[u8], password: &str) -> Result<Opener, Error> {
        let unknown = || Error::unsupported("the encryption of the file is not supported");
        let damaged = || Error::damaged("the encryption of the file is damaged");
        let number = |key, standard| match get(d, key) {
            Value::Int(n) => *n,
            _ => standard,
        };
        let text = |key| match get(d, key) {
            Value::Str(s) => s.as_slice(),
            _ => &[],
        };
        if *get(d, "Filter") != name("Standard") {
            return Err(unknown());
        }
        let (version, revision) = (number("V", 0), number("R", 0));
        let filters = match get(d, "CF") {
            Value::Dict(filters) if version >= 4 => filters.clone(),
            _ => Dict::new(),
        };
        let method = |key| method_of(&filters, version, get(d, key));
        let (size, strings, streams) = match (version, revision) {
            (1, 2 | 3) => (5, Method::Rc4, Method::Rc4),
            (2, 2 | 3) => {
                let bits = number("Length", 40);
                if !(40..=128).contains(&bits) || bits % 8 != 0 {
                    return Err(unknown());
                }
                (bits as usize / 8, Method::Rc4, Method::Rc4)
            }
            (4, 4) => (16, method("StrF")?, method("StmF")?),
            (5, 5 | 6) => (32, method("StrF")?, method("StmF")?),
            _ => return Err(unknown()),
        };
        // Some programs write it without the sign.
        let permissions = number("P", 0) as u32;
        let plain_metadata = version >= 4 && *get(d, "EncryptMetadata") == Value::Bool(false);
        let (o, u) = (text("O"), text("U"));
        let key = if version == 5 {
            let (o, u) = (
                first::<48>(o).ok_or_else(damaged)?,
                first::<48>(u).ok_or_else(damaged)?,
            );
            let wrapped = [text("OE"), text("UE")].map(|v| first::<32>(v).copied());
            let [Some(oe), Some(ue)] = wrapped else {
                return Err(damaged());
            };
            new_key(password.as_bytes(), (o, oe), (u, ue), revision)
        } else {
            let o = first::<32>(o).ok_or_else(damaged)?;
            let u = first::<16>(u).ok_or_else(damaged)?;
            let old = Old {
                o,
                u,
                id,
                permissions,
                strong: revision >= 3,
                plain_metadata,
                size,
            };
            old.key(password.as_bytes())
        };
        Ok(Opener {
            key: key.ok_or_else(Error::wrong_password)?,
            strings,
            streams,
            filters,
            version,
            plain_metadata,
            permissions: Permission(permissions & Permission::ALL.0),
        })
    }

    /// The encryption with a name.
    pub fn method(&self, name: &Value) -> Result<Method, Error> {
        method_of(&self.filters, self.version, name)
    }

    /// Decrypts a string or a stream of object `n`. Data that ends too early gives what is there, as in other readers.
    pub fn open(&self, method: Method, n: i64, generation: i64, data: &[u8]) -> Vec<u8> {
        let key = |salt: &[u8]| {
            let [a, b, c, ..] = n.to_le_bytes();
            let [d, e, ..] = generation.to_le_bytes();
            let size = (self.key.len() + 5).min(16);
            (md5_of(&[&self.key, &[a, b, c, d, e], salt]), size)
        };
        if method == Method::Plain {
            return data.to_vec();
        }
        if method == Method::Rc4 {
            let (key, size) = key(&[]);
            return rc4(key.get(..size).unwrap_or(&key), data);
        }
        let Some((iv, text)) = data.split_first_chunk::<16>() else {
            return Vec::new();
        };
        let mut out = text.as_chunks::<16>().0.as_flattened().to_vec();
        if method == Method::Aes128 {
            undo_cbc(&Aes128::new(&key(b"sAlT").0.into()), *iv, &mut out);
        } else if let Some(key) = first::<32>(&self.key) {
            undo_cbc(&Aes256::new(&(*key).into()), *iv, &mut out);
        }
        if let Some(padding @ 1..=16) = out.last().copied() {
            out.truncate(out.len().saturating_sub(padding.into()));
        }
        out
    }

    /// Decrypts the strings in a value of object `n`.
    pub fn open_strings(&self, n: i64, generation: i64, v: &mut Value) {
        match v {
            Value::Str(s) => *s = self.open(self.strings, n, generation, s),
            Value::Array(list) => {
                for v in list {
                    self.open_strings(n, generation, v);
                }
            }
            Value::Dict(d) | Value::Stream(d, _) => {
                for v in d.values_mut() {
                    self.open_strings(n, generation, v);
                }
            }
            _ => {}
        }
    }
}

/// The key of a file with 256 bits, when the password is one of it. Each password has what checks it and what wraps the key.
fn new_key(
    password: &[u8],
    (o, oe): (&[u8; 48], [u8; 32]),
    (u, ue): (&[u8; 48], [u8; 32]),
    revision: i64,
) -> Option<Vec<u8>> {
    let password = password.get(..127).unwrap_or(password);
    let hash = |salt: &[u8], u: &[u8]| {
        if revision == 5 {
            // of Acrobat 9, before PDF 2.0
            return Sha256::new()
                .chain_update(password)
                .chain_update(salt)
                .chain_update(u)
                .finalize()
                .into();
        }
        hash256(password, salt, u)
    };
    for (check, mut key, more) in [(o, oe, u.as_slice()), (u, ue, &[])] {
        let (want, salts) = check.split_at(32);
        let (check, wrap) = salts.split_at(8);
        let got: [u8; 32] = hash(check, more);
        if got == want {
            let wrap: [u8; 32] = hash(wrap, more);
            undo_cbc(&Aes256::new(&wrap.into()), [0; 16], &mut key);
            return Some(key.to_vec());
        }
    }
    None
}

/// What checks the passwords of a file with up to 128 bits.
struct Old<'a> {
    o: &'a [u8; 32],
    /// The part that counts.
    u: &'a [u8; 16],
    id: &'a [u8],
    permissions: u32,
    /// Not the first version, of 40 bits: it hashes more often.
    strong: bool,
    plain_metadata: bool,
    size: usize,
}

impl Old<'_> {
    /// The key, when the password is one of the file.
    fn key(&self, password: &[u8]) -> Option<Vec<u8>> {
        // Some programs, such as those in PHP, take the bytes of UTF-8 as they are. PDF has its own encoding, which differs
        // from Latin-1 for letters such as the euro sign.
        let own = std::str::from_utf8(password).ok();
        let own = own.and_then(|s| s.chars().map(text_byte).collect::<Option<Vec<u8>>>());
        self.key_of(&old_password(password))
            .or_else(|| self.key_of(&filled(&own?)))
            .or_else(|| self.key_of(&filled(password)))
    }

    fn key_of(&self, password: &[u8; 32]) -> Option<Vec<u8>> {
        self.key_of_user(password).or_else(|| {
            // the owner password unwraps the other one
            let mut hash = md5_of(&[password]);
            if self.strong {
                for _ in 0..50 {
                    hash = md5_of(&[&hash]);
                }
            }
            let user = self.rc4(hash.get(..self.size)?, self.o, true);
            self.key_of_user(first::<32>(&user)?)
        })
    }

    fn key_of_user(&self, password: &[u8; 32]) -> Option<Vec<u8>> {
        let more: &[u8] = if self.plain_metadata { &[0xFF; 4] } else { &[] };
        let permissions = self.permissions.to_le_bytes();
        let mut hash = md5_of(&[password, self.o, &permissions, self.id, more]);
        if self.strong {
            for _ in 0..50 {
                hash = md5_of(&[hash.get(..self.size)?]);
            }
        }
        let key = hash.get(..self.size)?;
        let want = if self.strong {
            self.rc4(key, &md5_of(&[&PASSWORD_FILL, self.id]), false)
        } else {
            rc4(key, &PASSWORD_FILL)
        };
        want.starts_with(self.u).then(|| key.to_vec())
    }

    /// RC4, and in a later version 20 times with changed keys.
    fn rc4(&self, key: &[u8], data: &[u8], back: bool) -> Vec<u8> {
        if !self.strong {
            return rc4(key, data);
        }
        (0..20).fold(data.to_vec(), |data, i| {
            let change = if back { 19 - i } else { i };
            let key: Vec<u8> = key.iter().map(|c| c ^ change).collect();
            rc4(&key, &data)
        })
    }
}
