use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce, aead::AeadInPlace};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use zeroize::Zeroizing;

pub const PAGE: u64 = 4096;
pub const START: u64 = PAGE * 4;
pub const BLOCK: usize = 4 * 1024 * 1024;
pub const INDEX_LIMIT: usize = 128 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"VOXELVXL";
const SUITE: [u8; 8] = [1, 0, 1, 1, 1, 0, 0, 0];
const KDF: [u32; 3] = [64 * 1024, 3, 1];
const HEADER_BYTES: usize = 172;
const NONCE: usize = 24;
const TAG: usize = 16;
const BLOCK_HEADER: usize = 44;

pub type Key = Zeroizing<[u8; 32]>;

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("Random generator: {e}"))?;
    Ok(bytes)
}

fn password_key(password: &[u8], salt: &[u8]) -> Result<Key> {
    let params = Params::new(KDF[0], KDF[1], KDF[2], Some(32))
        .map_err(|e| anyhow!("Argon2 parameters: {e}"))?;
    let mut key = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut *key)
        .map_err(|e| anyhow!("Argon2id: {e}"))?;
    Ok(key)
}

pub struct Keys {
    blocks: Key,
    index: Key,
    pointers: Key,
}

impl Keys {
    pub fn derive(master: &Key, uuid: &[u8; 16]) -> Result<Self> {
        let kdf = Hkdf::<Sha256>::new(Some(uuid), &**master);
        let derive = |label: &[u8]| {
            let mut key = Zeroizing::new([0; 32]);
            kdf.expand(label, &mut *key)
                .map_err(|e| anyhow!("HKDF: {e}"))?;
            Ok::<_, anyhow::Error>(key)
        };
        Ok(Self {
            blocks: derive(b"Voxel VXL1 data")?,
            index: derive(b"Voxel VXL1 catalog")?,
            pointers: derive(b"Voxel VXL1 publication")?,
        })
    }

    fn record(&self, kind: Kind) -> &Key {
        match kind {
            Kind::Data => &self.blocks,
            Kind::Index => &self.index,
        }
    }
}

pub(crate) fn seal(key: &Key, nonce: &[u8], aad: &[u8], bytes: &mut Vec<u8>) -> Result<()> {
    XChaCha20Poly1305::new((&**key).into())
        .encrypt_in_place(XNonce::from_slice(nonce), aad, bytes)
        .map_err(|_| anyhow!("Vault encryption failed"))
}

pub(crate) fn unseal(key: &Key, nonce: &[u8], aad: &[u8], bytes: &mut Vec<u8>) -> Result<()> {
    XChaCha20Poly1305::new((&**key).into())
        .decrypt_in_place(XNonce::from_slice(nonce), aad, bytes)
        .map_err(|_| anyhow!("Vault authentication failed"))
}

pub fn number(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("fixed u64 field"))
}

#[derive(Clone)]
pub struct Header {
    bytes: [u8; HEADER_BYTES],
    pub uuid: [u8; 16],
    pub generation: u64,
    pub slot: u8,
}

impl Header {
    pub fn new(
        uuid: [u8; 16],
        generation: u64,
        slot: u8,
        master: &Key,
        password: &[u8],
    ) -> Result<Self> {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..16].copy_from_slice(&SUITE);
        bytes[16..32].copy_from_slice(&uuid);
        bytes[32..40].copy_from_slice(&generation.to_le_bytes());
        for (field, value) in bytes[40..52].chunks_exact_mut(4).zip(KDF) {
            field.copy_from_slice(&value.to_le_bytes());
        }
        bytes[52..68].copy_from_slice(&random::<16>()?);
        bytes[68..92].copy_from_slice(&random::<NONCE>()?);
        let key = password_key(password, &bytes[52..68])?;
        let mut wrapped = Zeroizing::new(master.to_vec());
        seal(&key, &bytes[68..92], &bytes[..68], &mut wrapped)?;
        bytes[92..140].copy_from_slice(&wrapped);
        let hash = Sha256::digest(&bytes[..140]);
        bytes[140..].copy_from_slice(&hash);
        Ok(Self {
            bytes,
            uuid,
            generation,
            slot,
        })
    }

    pub fn read(io: &mut (impl Read + Seek + ?Sized), slot: u8) -> Result<Self> {
        let mut bytes = [0; HEADER_BYTES];
        read_at(io, PAGE * u64::from(slot), &mut bytes)?;
        ensure!(
            &bytes[..8] == MAGIC && bytes[8..16] == SUITE,
            "Unknown VXL version or suite"
        );
        ensure!(
            Sha256::digest(&bytes[..140])[..] == bytes[140..],
            "Torn VXL key envelope"
        );
        ensure!(
            bytes[40..52]
                .chunks_exact(4)
                .zip(KDF)
                .all(|(bytes, expected)| bytes == expected.to_le_bytes()),
            "Unsupported VXL KDF parameters"
        );
        let generation = number(&bytes[32..40]);
        ensure!(generation > 0, "Invalid VXL key envelope generation");
        Ok(Self {
            uuid: bytes[16..32].try_into()?,
            bytes,
            generation,
            slot,
        })
    }

    pub fn unlock(&self, password: &[u8]) -> Result<Key> {
        let key = password_key(password, &self.bytes[52..68])?;
        let mut wrapped = Zeroizing::new(self.bytes[92..140].to_vec());
        unseal(&key, &self.bytes[68..92], &self.bytes[..68], &mut wrapped)
            .context("Wrong password or damaged key envelope")?;
        let mut master = Zeroizing::new([0; 32]);
        master.copy_from_slice(&wrapped);
        Ok(master)
    }

    pub fn write(&self, io: &mut (impl Write + Seek + ?Sized)) -> Result<()> {
        write_at(io, PAGE * u64::from(self.slot), &self.bytes)
    }
}

pub fn read_at(io: &mut (impl Read + Seek + ?Sized), at: u64, bytes: &mut [u8]) -> Result<()> {
    io.seek(SeekFrom::Start(at))?;
    io.read_exact(bytes)?;
    Ok(())
}

pub fn write_at(io: &mut (impl Write + Seek + ?Sized), at: u64, bytes: &[u8]) -> Result<()> {
    io.seek(SeekFrom::Start(at))?;
    io.write_all(bytes)?;
    Ok(())
}

fn aad(uuid: &[u8; 16], offset: u64, header: &[u8]) -> Vec<u8> {
    let mut aad = uuid.to_vec();
    aad.extend(offset.to_le_bytes());
    aad.extend_from_slice(header);
    aad
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub slot: u8,
    pub generation: u64,
    pub index: u64,
    pub end: u64,
    pub plain: u64,
}

impl Pointer {
    pub fn read(
        io: &mut (impl Read + Seek + ?Sized),
        keys: &Keys,
        uuid: &[u8; 16],
        slot: u8,
    ) -> Result<Self> {
        let offset = PAGE * (u64::from(slot) + 2);
        let mut nonce = [0; NONCE];
        let mut bytes = vec![0; 32 + TAG];
        read_at(io, offset, &mut nonce)?;
        io.read_exact(&mut bytes)?;
        unseal(
            &keys.pointers,
            &nonce,
            &aad(uuid, offset, b"index pointer"),
            &mut bytes,
        )?;
        Ok(Self {
            slot,
            generation: number(&bytes[..8]),
            index: number(&bytes[8..16]),
            end: number(&bytes[16..24]),
            plain: number(&bytes[24..32]),
        })
    }

    pub fn write(
        self,
        io: &mut (impl Write + Seek + ?Sized),
        keys: &Keys,
        uuid: &[u8; 16],
    ) -> Result<()> {
        let offset = PAGE * (u64::from(self.slot) + 2);
        let mut bytes: Vec<_> = [self.generation, self.index, self.end, self.plain]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect();
        let nonce = random::<NONCE>()?;
        seal(
            &keys.pointers,
            &nonce,
            &aad(uuid, offset, b"index pointer"),
            &mut bytes,
        )?;
        write_at(io, offset, &nonce)?;
        io.write_all(&bytes)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Kind {
    Data = 1,
    Index = 2,
}

impl Kind {
    fn limit(self) -> usize {
        match self {
            Self::Data => BLOCK,
            Self::Index => INDEX_LIMIT,
        }
    }
}

pub fn append(
    io: &mut (impl Write + Seek + ?Sized),
    keys: &Keys,
    uuid: &[u8; 16],
    kind: Kind,
    plain: &[u8],
    level: i32,
) -> Result<u64> {
    ensure!(
        !plain.is_empty() && plain.len() <= kind.limit(),
        "VXL record too large"
    );
    let compressed = Zeroizing::new(if level > 0 {
        zstd::bulk::compress(plain, level)?
    } else {
        Vec::new()
    });
    let use_zstd =
        level > 0 && compressed.len() <= plain.len().saturating_sub((plain.len() / 100).max(32));
    let mut bytes = if use_zstd {
        compressed
    } else {
        Zeroizing::new(plain.to_vec())
    };
    let offset = io.seek(SeekFrom::End(0))?;
    let mut header = [0; BLOCK_HEADER];
    header[..NONCE].copy_from_slice(&random::<NONCE>()?);
    header[24] = kind as u8;
    header[25] = u8::from(use_zstd);
    header[28..36].copy_from_slice(&(plain.len() as u64).to_le_bytes());
    header[36..44].copy_from_slice(&((bytes.len() + TAG) as u64).to_le_bytes());
    seal(
        keys.record(kind),
        &header[..NONCE],
        &aad(uuid, offset, &header),
        &mut bytes,
    )?;
    io.write_all(&header)?;
    io.write_all(&bytes)?;
    Ok(offset)
}

pub fn read(
    io: &mut (impl Read + Seek + ?Sized),
    keys: &Keys,
    uuid: &[u8; 16],
    kind: Kind,
    offset: u64,
    limit: u64,
) -> Result<(Zeroizing<Vec<u8>>, u64)> {
    ensure!(
        offset >= START
            && offset
                .checked_add(BLOCK_HEADER as u64)
                .is_some_and(|end| end <= limit),
        "Invalid VXL offset"
    );
    let mut header = [0; BLOCK_HEADER];
    read_at(io, offset, &mut header)?;
    let size = number(&header[28..36]);
    let packed = number(&header[36..44]);
    let end = offset
        .checked_add(BLOCK_HEADER as u64)
        .and_then(|at| at.checked_add(packed))
        .filter(|&end| end <= limit)
        .context("Invalid VXL record end")?;
    ensure!(
        header[24] == kind as u8
            && header[25] <= 1
            && header[26..28] == [0, 0]
            && size > 0
            && size <= kind.limit() as u64
            && packed > TAG as u64
            && packed <= size + TAG as u64,
        "Invalid VXL record header"
    );
    let mut bytes = Zeroizing::new(vec![0; packed as usize]);
    io.read_exact(&mut bytes)?;
    unseal(
        keys.record(kind),
        &header[..NONCE],
        &aad(uuid, offset, &header),
        &mut bytes,
    )?;
    if header[25] == 1 {
        let mut decoded = Zeroizing::new(vec![0; size as usize]);
        ensure!(
            zstd::bulk::decompress_to_buffer(&bytes, &mut decoded[..])? == size as usize,
            "VXL decompressed size mismatch"
        );
        bytes = decoded;
    }
    ensure!(bytes.len() as u64 == size, "VXL record size mismatch");
    Ok((bytes, end))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn authenticated_random_access_beyond_four_gibibytes() {
        let mut file = tempfile::tempfile().unwrap();
        let offset = 5_u64 * 1024 * 1024 * 1024 + 13;
        file.set_len(offset).unwrap();
        let master = Zeroizing::new([24; 32]);
        let uuid = [7; 16];
        let keys = Keys::derive(&master, &uuid).unwrap();
        let data = b"64-bit record offset";
        assert_eq!(
            append(&mut file, &keys, &uuid, Kind::Data, data, 3).unwrap(),
            offset
        );
        let end = file.metadata().unwrap().len();
        let (decoded, next) = read(&mut file, &keys, &uuid, Kind::Data, offset, end).unwrap();
        assert_eq!(&decoded[..], data);
        assert_eq!(next, end);
        assert!(read(&mut file, &keys, &[0; 16], Kind::Data, offset, end).is_err());
        assert!(read(&mut file, &keys, &uuid, Kind::Index, offset, end).is_err());
    }
}
