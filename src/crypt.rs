use std::fmt;
use std::ops::BitOr;

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes256};
use md5::Md5;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::error::Error;
use crate::object::{Dict, Value, dict, name, string};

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
