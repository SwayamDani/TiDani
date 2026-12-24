//! The fixed-width vector files beside `index.db`, memory-mapped.
//!
//! ```text
//! {db}-vectors.b1    sign-bit code per slot (dim/8 bytes)
//! {db}-vectors.i8    int8 tier per slot (tier dims bytes), only with the tier
//! {db}-vectors.own   owner per slot: the texts.text_id the record was written for (i64)
//! {db}-vectors.lvl   level code per slot (u32, 0 = free); holds the lock and the clean flag
//! ```
//!
//! Each file starts with a 64-byte header (magic, kind, record size, model
//! fingerprint; the clean flag in `.lvl`). Slot `s` lives at `64 + s·record`.
//! See `mod.rs` for how the files stay consistent with SQLite.
//!
//! # Encryption at rest
//!
//! With a key, the `.b1` and `.i8` files (content-derived: a sign code or an
//! int8 projection of a chunk's embedding) are encrypted with AES-256-CTR,
//! which keeps their length and slot layout. The header of each holds 16 random
//! bytes of salt (bytes 24..40) and a flag (byte 40: 1 = encrypted); the file's
//! key is `master.derive_with(purpose::VECTORS, salt)`. The counter block of
//! block `j` of the record written for text `text_id` is `text_id` (i64 LE) ||
//! `j` (u64 LE), so a record's keystream depends on its owner, never on its
//! slot. Text ids are AUTOINCREMENT and a new or reset file set gets a new salt.
//! The `.own` (text ids) and `.lvl` (level codes) files are not
//! content-derived and stay plaintext.
//!
//! **Ciphertext cannot be read by accident.** `Region` and every field of
//! `VectorFiles` are private to this module, so the raw slot accessors are
//! unreachable from the rest of the crate: other code gets codes only through
//! the decrypting methods of `VectorFiles` (`write_record`, `bits_of`,
//! `int8_of`, `int8_cosine_at`, `scan`). New code that reads `.b1`/`.i8`
//! bytes directly (a clustering pass, say) fails to compile and must go
//! through them.

use super::quant::{self, int8_cosine, BitQuery, TopK};
use crate::error::{Error, Result};
use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes256, Block};
use memmap2::MmapMut;
use ring::rand::{SecureRandom, SystemRandom};
use secrets::{purpose, StoreKey};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

pub(crate) const HEADER: usize = 64;
const MAGIC: &[u8; 8] = b"SWVEC\x00\x01\x00";
/// Slots added at least per growth step (growth is otherwise a quarter of the
/// capacity). At 60 bytes a slot (bits, owner, level) 4,096 slots made an
/// empty or tiny index 245 KB of vector files before it held anything; 256
/// slots is 15 KB, and the geometric step keeps regrowth rare at scale.
const GROW_MIN: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Bits = 1,
    Int8 = 2,
    Owner = 3,
    Level = 4,
    /// The 4-bit hot tier (packed nibbles; an all-zero record means absent).
    Nib = 5,
}

impl Kind {
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Kind::Bits => "-vectors.b1",
            Kind::Int8 => "-vectors.i8",
            Kind::Owner => "-vectors.own",
            Kind::Level => "-vectors.lvl",
            Kind::Nib => "-vectors.i4",
        }
    }
}

pub(crate) fn path_for(db: &Path, kind: Kind) -> PathBuf {
    let mut s = db.as_os_str().to_owned();
    s.push(kind.suffix());
    PathBuf::from(s)
}

/// Header bytes of the salt and the encrypted flag of an encrypted file.
const SALT_AT: usize = 24;
const SALT_LEN: usize = 16;
const ENC_AT: usize = 40;
/// Value of the flag byte of an encrypted file (1 was the format without id
/// reservation; such files are refused).
const ENC_FLAG: u8 = 2;
/// Header bytes 41..49 of the `.b1` file: `reserved_upto`, a u64 LE. Text ids
/// below it may have been used for a record (see `VectorFiles::reserve`).
const RESERVED_AT: usize = 41;

/// One mapped file. Private to this module on purpose (see the module docs).
struct Region {
    kind: Kind,
    file: File,
    map: MmapMut,
    rec: usize,
    /// The file's cipher, for the encrypted kinds of a keyed index.
    cipher: Option<Aes256>,
}

fn encrypted_kind(kind: Kind) -> bool {
    matches!(kind, Kind::Bits | Kind::Int8 | Kind::Nib)
}

fn mismatch(path: &Path, found_encrypted: bool) -> Error {
    Error::Incompatible {
        path: path.display().to_string(),
        what: "encryption",
        found: if found_encrypted { "encrypted" } else { "plaintext" }.into(),
        expected: if found_encrypted { "plaintext" } else { "encrypted" }.into(),
    }
}

fn counter(text_id: i64, block: u64) -> Block {
    let mut b = Block::default();
    b[..8].copy_from_slice(&text_id.to_le_bytes());
    b[8..].copy_from_slice(&block.to_le_bytes());
    b
}

/// XORs `buf`, the record of `text_id`, with its keystream (encrypts and
/// decrypts alike). Up to 16 blocks go through one `encrypt_blocks`.
fn xor_record(cipher: &Aes256, text_id: i64, buf: &mut [u8]) {
    let mut ks = [Block::default(); 16];
    for (ci, chunk) in buf.chunks_mut(256).enumerate() {
        let n = chunk.len().div_ceil(16);
        for (j, k) in ks[..n].iter_mut().enumerate() {
            *k = counter(text_id, (ci * 16 + j) as u64);
        }
        cipher.encrypt_blocks(&mut ks[..n]);
        for (part, k) in chunk.chunks_mut(16).zip(ks.iter()) {
            xor_into(part, k);
        }
    }
}

/// `part ^= k` (`part` at most 16 bytes), in 8-byte words.
#[inline]
fn xor_into(part: &mut [u8], k: &[u8]) {
    let whole = part.len() - part.len() % 8;
    let (head, tail) = part.split_at_mut(whole);
    for (w, kw) in head.as_chunks_mut::<8>().0.iter_mut().zip(k.as_chunks::<8>().0) {
        let v = u64::from_ne_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]])
            ^ u64::from_ne_bytes([kw[0], kw[1], kw[2], kw[3], kw[4], kw[5], kw[6], kw[7]]);
        w.copy_from_slice(&v.to_ne_bytes());
    }
    for (b, x) in tail.iter_mut().zip(&k[whole..]) {
        *b ^= x;
    }
}

fn file_cipher(master: &StoreKey, salt: &[u8]) -> Aes256 {
    let k = master.derive_with(purpose::VECTORS, salt);
    Aes256::new(aes::cipher::generic_array::GenericArray::from_slice(k.expose()))
}

fn map(file: &File) -> Result<MmapMut> {
    // SAFETY: the mapping is only ever accessed through `VectorFiles`, which
    // sits behind an RwLock (writes take it exclusively), and the files are
    // locked against other `Index` instances (`flock` on the .lvl file). The
    // remaining hazard is another program truncating the file while it is
    // mapped, which would fault rather than corrupt; the files are private to
    // the index like `index.db` itself.
    Ok(unsafe { MmapMut::map_mut(file)? })
}

impl Region {
    /// Opens or creates the file. Returns the region and whether it was new.
    fn open(db: &Path, kind: Kind, rec: usize, fingerprint: u64, key: Option<&StoreKey>) -> Result<(Region, bool)> {
        let path = path_for(db, kind);
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        let len = file.metadata()?.len() as usize;
        let fresh = len == 0;
        if fresh {
            file.set_len(HEADER as u64)?;
        } else if len < HEADER || !(len - HEADER).is_multiple_of(rec) {
            return Err(Error::VectorStore(format!(
                "{} has length {len}, not a header plus whole {rec}-byte records",
                path.display()
            )));
        }
        let mut map = map(&file)?;
        let mut cipher = None;
        if fresh {
            let h = &mut map[..HEADER];
            h[..8].copy_from_slice(MAGIC);
            h[8..12].copy_from_slice(&(kind as u32).to_le_bytes());
            h[12..16].copy_from_slice(&(rec as u32).to_le_bytes());
            h[16..24].copy_from_slice(&fingerprint.to_le_bytes());
            if let (true, Some(k)) = (encrypted_kind(kind), key) {
                SystemRandom::new()
                    .fill(&mut h[SALT_AT..SALT_AT + SALT_LEN])
                    .map_err(|_| std::io::Error::other("the operating system gave no randomness"))?;
                h[ENC_AT] = ENC_FLAG;
                cipher = Some(file_cipher(k, &h[SALT_AT..SALT_AT + SALT_LEN]));
            }
            map.flush()?;
            file.sync_all()?;
        } else {
            let h = &map[..HEADER];
            let k = u32::from_le_bytes([h[8], h[9], h[10], h[11]]);
            let r = u32::from_le_bytes([h[12], h[13], h[14], h[15]]) as usize;
            let fp = u64::from_le_bytes([h[16], h[17], h[18], h[19], h[20], h[21], h[22], h[23]]);
            if &h[..8] != MAGIC || k != kind as u32 || r != rec {
                return Err(Error::VectorStore(format!("{} is not a vector file of this format", path.display())));
            }
            if fp != fingerprint {
                return Err(Error::Incompatible {
                    path: path.display().to_string(),
                    what: "vector file model",
                    found: format!("{fp:016x}"),
                    expected: format!("{fingerprint:016x}"),
                });
            }
            if encrypted_kind(kind) {
                let enc = h[ENC_AT] != 0;
                if enc != key.is_some() {
                    return Err(mismatch(&path, enc));
                }
                if enc && h[ENC_AT] != ENC_FLAG {
                    return Err(Error::Incompatible {
                        path: path.display().to_string(),
                        what: "encryption",
                        found: "encrypted, older vector file format".into(),
                        expected: "the current format".into(),
                    });
                }
                if let Some(k) = key {
                    cipher = Some(file_cipher(k, &h[SALT_AT..SALT_AT + SALT_LEN]));
                }
            }
        }
        Ok((Region { kind, file, map, rec, cipher }, fresh))
    }

    fn capacity(&self) -> usize {
        (self.map.len() - HEADER) / self.rec
    }

    fn data(&self, slots: usize) -> &[u8] {
        &self.map[HEADER..HEADER + slots * self.rec]
    }

    fn slot(&self, s: usize) -> &[u8] {
        let o = HEADER + s * self.rec;
        &self.map[o..o + self.rec]
    }

    fn slot_mut(&mut self, s: usize) -> &mut [u8] {
        let o = HEADER + s * self.rec;
        &mut self.map[o..o + self.rec]
    }

    fn grow(&mut self, cap: usize) -> Result<()> {
        self.map.flush_async()?;
        self.file.set_len((HEADER + cap * self.rec) as u64)?;
        self.map = map(&self.file)?;
        Ok(())
    }
}

/// Test hook: the text ids whose records were encrypted on this thread since
/// `start`, to prove no counter is used twice.
#[doc(hidden)]
pub mod counter_log {
    use std::cell::RefCell;
    thread_local! {
        static LOG: RefCell<Option<Vec<i64>>> = const { RefCell::new(None) };
    }
    /// Starts (and clears) the log of this thread.
    pub fn start() {
        LOG.with(|l| *l.borrow_mut() = Some(Vec::new()));
    }
    /// Stops the log and returns it.
    pub fn take() -> Vec<i64> {
        LOG.with(|l| l.borrow_mut().take().unwrap_or_default())
    }
    pub(super) fn note(id: i64) {
        LOG.with(|l| {
            if let Some(v) = l.borrow_mut().as_mut() {
                v.push(id);
            }
        });
    }
}

/// Writes a record into a region, encrypting it first if the region is.
fn put(r: &mut Region, slot: usize, text_id: i64, plain: &[u8]) {
    if let Some(c) = &r.cipher {
        if r.kind == Kind::Bits {
            counter_log::note(text_id);
        }
        let mut buf = plain.to_vec();
        xor_record(c, text_id, &mut buf);
        r.slot_mut(slot).copy_from_slice(&buf);
    } else {
        r.slot_mut(slot).copy_from_slice(plain);
    }
}

/// Reads a record from a region, decrypting it if the region is encrypted.
fn get(r: &Region, slot: usize, text_id: i64) -> Vec<u8> {
    let mut v = r.slot(slot).to_vec();
    if let Some(c) = &r.cipher {
        xor_record(c, text_id, &mut v);
    }
    v
}

/// All vector files of one index, opened together.
pub(crate) struct VectorFiles {
    bits: Region,
    int8: Option<Region>,
    nib: Option<Region>,
    owner: Region,
    level: Region,
    /// Slots below this may be in use (meta.next_slot as last applied).
    pub(crate) high: usize,
    /// The handle holding the `flock`; released when the files are dropped.
    _lock: File,
}

/// Offset of the clean flag in the `.lvl` header.
const CLEAN_AT: usize = 24;

impl VectorFiles {
    /// Opens (or creates) the files. Returns them and whether every file was
    /// created just now. Holds an exclusive lock on the `.lvl` file for the
    /// life of the result. With `reset` (the index holds no texts, so no
    /// record can matter) whatever is there is discarded first, which also
    /// recovers from a crash while the files were being created.
    pub(crate) fn open(
        db: &Path,
        code_bytes: usize,
        int8_bytes: Option<usize>,
        nib_bytes: Option<usize>,
        fingerprint: u64,
        reset: bool,
        key: Option<&StoreKey>,
    ) -> Result<(VectorFiles, bool)> {
        let lock =
            OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path_for(db, Kind::Level))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(Error::VectorStore(format!(
                    "{} is open in another Index (one Index per database, one process)",
                    path_for(db, Kind::Level).display()
                )))
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        if reset {
            for kind in [Kind::Bits, Kind::Int8, Kind::Nib, Kind::Owner, Kind::Level] {
                let p = path_for(db, kind);
                if (kind == Kind::Int8 && int8_bytes.is_none()) || (kind == Kind::Nib && nib_bytes.is_none()) {
                    match std::fs::remove_file(&p) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                        _ => {}
                    }
                } else if p.exists() {
                    OpenOptions::new().write(true).open(&p)?.set_len(0)?;
                }
            }
        }
        let (level, f0) = Region::open(db, Kind::Level, 4, fingerprint, None)?;
        let (owner, f1) = Region::open(db, Kind::Owner, 8, fingerprint, None)?;
        let (bits, f2) = Region::open(db, Kind::Bits, code_bytes, fingerprint, key)?;
        let (int8, f3) = match int8_bytes {
            Some(n) => {
                let (r, f) = Region::open(db, Kind::Int8, n, fingerprint, key)?;
                (Some(r), f)
            }
            None => {
                if path_for(db, Kind::Int8).exists() {
                    return Err(Error::Incompatible {
                        path: db.display().to_string(),
                        what: "int8 tier",
                        found: "present".into(),
                        expected: "absent".into(),
                    });
                }
                (None, f0)
            }
        };
        let (nib, f4) = match nib_bytes {
            Some(n) => {
                let (r, f) = Region::open(db, Kind::Nib, n, fingerprint, key)?;
                (Some(r), f)
            }
            None => {
                if path_for(db, Kind::Nib).exists() {
                    return Err(Error::Incompatible {
                        path: db.display().to_string(),
                        what: "4-bit hot tier",
                        found: "present".into(),
                        expected: "absent".into(),
                    });
                }
                (None, f0)
            }
        };
        let fresh = f0 && f1 && f2 && f3 && f4;
        let mut v = VectorFiles { bits, int8, nib, owner, level, high: 0, _lock: lock };
        // A set of files where some are new and others are not lost a file:
        // treat like any other mismatch (the caller sees an error, rebuilds).
        if !fresh && (f0 || f1 || f2 || f3 || f4) {
            return Err(Error::VectorStore(format!("some vector files beside {} are missing", db.display())));
        }
        // All regions share one capacity.
        let cap = v.regions().map(|r| r.capacity()).max().unwrap_or(0);
        v.ensure(cap)?;
        Ok((v, fresh))
    }

    fn regions(&self) -> impl Iterator<Item = &Region> {
        [Some(&self.bits), self.int8.as_ref(), self.nib.as_ref(), Some(&self.owner), Some(&self.level)]
            .into_iter()
            .flatten()
    }

    fn regions_mut(&mut self) -> impl Iterator<Item = &mut Region> {
        [Some(&mut self.bits), self.int8.as_mut(), self.nib.as_mut(), Some(&mut self.owner), Some(&mut self.level)]
            .into_iter()
            .flatten()
    }

    pub(crate) fn capacity(&self) -> usize {
        self.level.capacity()
    }

    /// Makes room for `slots` slots. New slots read as free (zero level).
    pub(crate) fn ensure(&mut self, slots: usize) -> Result<()> {
        if self.regions().all(|r| r.capacity() >= slots) {
            return Ok(());
        }
        let cur = self.capacity();
        let cap = slots.max(cur + (cur / 4).max(GROW_MIN));
        for r in self.regions_mut() {
            if r.capacity() < cap {
                r.grow(cap)?;
            }
        }
        Ok(())
    }

    pub(crate) fn clean(&self) -> bool {
        self.level.map[CLEAN_AT] == 1
    }

    /// Records the clean flag durably (data first when marking clean).
    pub(crate) fn set_clean(&mut self, clean: bool) -> Result<()> {
        if clean {
            self.sync_all()?;
        }
        self.level.map[CLEAN_AT] = clean as u8;
        self.level.map.flush_range(0, HEADER)?;
        self.level.file.sync_data()?;
        Ok(())
    }

    pub(crate) fn sync_all(&mut self) -> Result<()> {
        for r in self.regions_mut() {
            r.map.flush()?;
            r.file.sync_data()?;
        }
        Ok(())
    }

    /// Makes written codes and owners durable (before the SQLite commit that
    /// makes them live). `msync(MS_SYNC)` writes the dirty pages and, on
    /// Linux, is an `fdatasync` of the range, which includes a size change
    /// from growth; one device flush per file.
    pub(crate) fn sync_records(&mut self) -> Result<()> {
        for r in
            [Some(&mut self.bits), self.int8.as_mut(), self.nib.as_mut(), Some(&mut self.owner)].into_iter().flatten()
        {
            r.map.flush()?;
        }
        Ok(())
    }

    pub(crate) fn level_code(&self, s: usize) -> u32 {
        let b = self.level.slot(s);
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    pub(crate) fn set_level_code(&mut self, s: usize, code: u32) {
        self.level.slot_mut(s).copy_from_slice(&code.to_le_bytes());
    }

    /// Writes the record of `text_id` into `slot`: the plaintext codes never
    /// reach the mapped pages of an encrypted file.
    pub(crate) fn write_record(&mut self, slot: usize, text_id: i64, bits: &[u8], int8: Option<&[u8]>) {
        put(&mut self.bits, slot, text_id, bits);
        if let (Some(r), Some(b)) = (self.int8.as_mut(), int8) {
            put(r, slot, text_id, b);
        }
        // A reused slot must not keep the previous text's 4-bit code.
        if let Some(r) = self.nib.as_mut() {
            r.slot_mut(slot).fill(0);
        }
        self.set_owner(slot, text_id);
    }

    /// Whether `slot` holds a 4-bit code (its first 16 bytes are not all zero, in plaintext or ciphertext).
    pub(crate) fn nib_present(&self, slot: usize) -> bool {
        self.nib.as_ref().is_some_and(|r| r.slot(slot).iter().take(16).any(|&b| b != 0))
    }

    /// Stores the 4-bit code of the text owning `slot`.
    pub(crate) fn write_nib(&mut self, slot: usize, text_id: i64, code: &[u8]) {
        let owner = text_id;
        if let Some(r) = self.nib.as_mut() {
            put(r, slot, owner, code);
        }
    }

    /// Forgets the 4-bit code of `slot`.
    pub(crate) fn clear_nib(&mut self, slot: usize) {
        if let Some(r) = self.nib.as_mut() {
            r.slot_mut(slot).fill(0);
        }
    }

    /// The decrypted 4-bit code of `slot`, if it has one.
    pub(crate) fn nib_of(&self, slot: usize) -> Option<Vec<u8>> {
        let r = self.nib.as_ref()?;
        self.nib_present(slot).then(|| get(r, slot, self.owner_of(slot)))
    }

    /// Cosine between the projected query `y` and the 4-bit code of `slot`, if it has one.
    pub(crate) fn nib_cosine_at(&self, y: &[f32], slot: usize) -> Option<f32> {
        let r = self.nib.as_ref()?;
        if !self.nib_present(slot) {
            return None;
        }
        Some(match &r.cipher {
            None => quant::nibble_cosine(y, r.slot(slot)),
            Some(_) => quant::nibble_cosine(y, &get(r, slot, self.owner_of(slot))),
        })
    }

    /// The sign code of `slot`, decrypted for its owner.
    pub(crate) fn bits_of(&self, slot: usize) -> Vec<u8> {
        get(&self.bits, slot, self.owner_of(slot))
    }

    /// The int8 code of `slot`, decrypted, if the index has the tier.
    pub(crate) fn int8_of(&self, slot: usize) -> Option<Vec<u8>> {
        self.int8.as_ref().map(|r| get(r, slot, self.owner_of(slot)))
    }

    /// For an encrypted index, the text ids below this may have been used for
    /// a record (durable); `None` for a plaintext one.
    pub(crate) fn reserved_upto(&self) -> Option<i64> {
        self.bits.cipher.as_ref()?;
        let h = &self.bits.map[RESERVED_AT..RESERVED_AT + 8];
        Some(u64::from_le_bytes(h.try_into().unwrap_or([0; 8])) as i64)
    }

    /// Raises `reserved_upto` and makes it durable. Called before any record
    /// with an id in the new range is written.
    pub(crate) fn reserve(&mut self, upto: i64) -> Result<()> {
        self.bits.map[RESERVED_AT..RESERVED_AT + 8].copy_from_slice(&(upto as u64).to_le_bytes());
        self.bits.map.flush_range(0, HEADER)?;
        self.bits.file.sync_data()?;
        Ok(())
    }

    pub(crate) fn has_int8(&self) -> bool {
        self.int8.is_some()
    }

    /// Cosine between the projected query `y` and the int8 code of `slot`
    /// (the index must have the tier). Plaintext files are read in place.
    pub(crate) fn int8_cosine_at(&self, y: &[f32], slot: usize) -> f32 {
        match &self.int8 {
            Some(r) if r.cipher.is_none() => int8_cosine(y, r.slot(slot)),
            Some(r) => int8_cosine(y, &get(r, slot, self.owner_of(slot))),
            None => 0.0,
        }
    }

    /// Offers every slot below `n` whose level code passes `max_code` to
    /// `top` (the level mask first, then the score). Plaintext files are
    /// scanned in place by [`quant::scan`]; encrypted ones decrypt only the
    /// eligible slots, a 256-slot block at a time, with one batched AES call
    /// per block, using each slot's owner for its counter.
    pub(crate) fn scan(&self, bq: &BitQuery, n: usize, max_code: u32, top: &mut TopK) {
        let levels = self.level.data(n);
        let Some(cipher) = &self.bits.cipher else {
            quant::scan(bq, self.bits.data(n), levels, max_code, top);
            return;
        };
        const BLOCK: usize = 256;
        let nb = bq.code_bytes();
        let nbl = nb.div_ceil(16);
        let codes = self.bits.data(n);
        let owners = self.owner.data(n);
        let mut thr = top.threshold();
        let mut eligible = [0u32; BLOCK];
        let mut ks: Vec<Block> = Vec::with_capacity(BLOCK * nbl);
        let mut plain = vec![0u8; nb];
        for (b, lvs) in levels.chunks(BLOCK * 4).enumerate() {
            let base = b * BLOCK;
            let mut m = 0;
            for (i, lv) in lvs.as_chunks::<4>().0.iter().enumerate() {
                let lv = u32::from_le_bytes([lv[0], lv[1], lv[2], lv[3]]);
                eligible[m] = (base + i) as u32;
                m += (lv.wrapping_sub(1) < max_code) as usize;
            }
            if m == 0 {
                continue;
            }
            ks.clear();
            for &slot in &eligible[..m] {
                let o = slot as usize * 8;
                let owner = i64::from_le_bytes(owners[o..o + 8].try_into().unwrap_or([0; 8]));
                ks.extend((0..nbl).map(|j| counter(owner, j as u64)));
            }
            cipher.encrypt_blocks(&mut ks);
            for (i, &slot) in eligible[..m].iter().enumerate() {
                let s = slot as usize;
                plain.copy_from_slice(&codes[s * nb..(s + 1) * nb]);
                for (part, k) in plain.chunks_mut(16).zip(&ks[i * nbl..(i + 1) * nbl]) {
                    xor_into(part, k);
                }
                let score = bq.score_raw(&plain);
                if score >= thr {
                    top.push(score, slot);
                    thr = top.threshold();
                }
            }
        }
    }

    pub(crate) fn owner_of(&self, s: usize) -> i64 {
        let b = self.owner.slot(s);
        i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }

    pub(crate) fn set_owner(&mut self, s: usize, text_id: i64) {
        self.owner.slot_mut(s).copy_from_slice(&text_id.to_le_bytes());
    }

    /// Bytes on disk of each file (apparent size).
    pub(crate) fn sizes(&self) -> Vec<(&'static str, u64)> {
        self.regions()
            .map(|r| {
                let name = match r.kind {
                    Kind::Bits => "vectors.b1",
                    Kind::Int8 => "vectors.i8",
                    Kind::Owner => "vectors.own",
                    Kind::Level => "vectors.lvl",
                    Kind::Nib => "vectors.i4",
                };
                (name, r.map.len() as u64)
            })
            .collect()
    }
}
