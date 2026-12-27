//! Windows' own protection for a user's secrets (DPAPI): only the same Windows account can open
//! what it closed.

use std::{io, ptr, slice};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
};

fn blob(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(io::Error::other)?,
        // Windows only reads the input.
        pbData: data.as_ptr().cast_mut(),
    })
}

fn take(done: i32, output: &CRYPT_INTEGER_BLOB) -> io::Result<Vec<u8>> {
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: after success Windows gives `cbData` bytes at `pbData`, which are the caller's
    // to free and are not used again.
    unsafe {
        let data = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(data)
    }
}

pub fn close(data: &[u8]) -> io::Result<Vec<u8>> {
    let (input, mut output) = (blob(data)?, blob(&[])?);
    // SAFETY: both blobs live through the call, and the optional parts are left out.
    let done = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    take(done, &output)
}

pub fn open(data: &[u8]) -> Option<Vec<u8>> {
    let (input, mut output) = (blob(data).ok()?, blob(&[]).ok()?);
    // SAFETY: as above.
    let done = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    take(done, &output).ok()
}
