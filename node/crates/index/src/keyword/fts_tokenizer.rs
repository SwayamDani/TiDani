//! An FTS5 tokenizer named `terms` that splits on single spaces and nothing
//! else.
//!
//! Terms come from the crate's [`Tokenizer`](crate::Tokenizer) and are handed
//! to FTS5 already normalised and space-separated, so what FTS5 stores is
//! exactly what the shared tokeniser produced: no second folding, no second
//! opinion about where words end. Registered on every connection that touches
//! the `lexical` table.

use rusqlite::ffi;
use rusqlite::Connection;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;

pub(crate) const NAME: &CStr = c"terms";

unsafe extern "C" fn x_create(
    _user: *mut c_void,
    _args: *mut *const c_char,
    _n: c_int,
    out: *mut *mut ffi::Fts5Tokenizer,
) -> c_int {
    // Stateless: any non-null pointer will do, and it is never dereferenced.
    *out = ptr::NonNull::<u8>::dangling().as_ptr() as *mut ffi::Fts5Tokenizer;
    ffi::SQLITE_OK
}

unsafe extern "C" fn x_delete(_t: *mut ffi::Fts5Tokenizer) {}

type TokenCb = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int, c_int) -> c_int;

unsafe extern "C" fn x_tokenize(
    _t: *mut ffi::Fts5Tokenizer,
    ctx: *mut c_void,
    _flags: c_int,
    text: *const c_char,
    n: c_int,
    x_token: Option<TokenCb>,
) -> c_int {
    let Some(x_token) = x_token else {
        return ffi::SQLITE_ERROR;
    };
    if n <= 0 || text.is_null() {
        return ffi::SQLITE_OK;
    }
    let bytes = std::slice::from_raw_parts(text as *const u8, n as usize);
    let mut start = 0usize;
    for i in 0..=bytes.len() {
        if i == bytes.len() || bytes[i] == b' ' {
            if i > start {
                let rc = x_token(
                    ctx,
                    0,
                    bytes[start..].as_ptr() as *const c_char,
                    (i - start) as c_int,
                    start as c_int,
                    i as c_int,
                );
                if rc != ffi::SQLITE_OK {
                    return rc;
                }
            }
            start = i + 1;
        }
    }
    ffi::SQLITE_OK
}

/// Registers the `terms` tokenizer on `conn`.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    unsafe {
        let db = conn.handle();
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        let rc = ffi::sqlite3_prepare_v2(db, c"SELECT fts5(?1)".as_ptr(), -1, &mut stmt, ptr::null_mut());
        if rc != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), Some("fts5 not available".into())));
        }
        let mut api: *mut ffi::fts5_api = ptr::null_mut();
        ffi::sqlite3_bind_pointer(
            stmt,
            1,
            &mut api as *mut *mut ffi::fts5_api as *mut c_void,
            c"fts5_api_ptr".as_ptr(),
            None,
        );
        ffi::sqlite3_step(stmt);
        ffi::sqlite3_finalize(stmt);
        if api.is_null() || (*api).iVersion < 2 {
            return Err(rusqlite::Error::SqliteFailure(
                ffi::Error::new(ffi::SQLITE_ERROR),
                Some("fts5_api unavailable".into()),
            ));
        }
        let mut tok =
            ffi::fts5_tokenizer { xCreate: Some(x_create), xDelete: Some(x_delete), xTokenize: Some(x_tokenize) };
        let create = (*api).xCreateTokenizer.expect("fts5_api.xCreateTokenizer");
        let rc = create(api, NAME.as_ptr(), ptr::null_mut(), &mut tok, None);
        if rc != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(rc), Some("registering fts5 tokenizer".into())));
        }
    }
    Ok(())
}
