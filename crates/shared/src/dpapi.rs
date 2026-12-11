//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) wrapper for encrypting
//! persisted Google session cookies tied to the current Windows user account.

#[cfg(target_os = "windows")]
mod win {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    /// Encrypts `plaintext` bytes using the current Windows user's DPAPI key.
    ///
    /// # Errors
    /// Returns an `Err` if `plaintext` is empty or the Win32 `CryptProtectData` call fails.
    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        if plaintext.is_empty() {
            return Err("Cannot DPAPI-protect empty payload".to_string());
        }

        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len())
                .map_err(|_| "Payload exceeds u32::MAX bytes".to_string())?,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| format!("DPAPI CryptProtectData failed: {e}"))?;
        }

        // Copy encrypted bytes out before releasing the Win32 heap allocation with LocalFree.
        let result = unsafe {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        }
        Ok(result)
    }

    /// Decrypts DPAPI `ciphertext` bytes previously encrypted by [`protect`] for this Windows user.
    ///
    /// # Errors
    /// Returns an `Err` if `ciphertext` is empty, corrupted, or belongs to another Windows user.
    pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        if ciphertext.is_empty() {
            return Err("DPAPI ciphertext is empty".to_string());
        }

        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(ciphertext.len())
                .map_err(|_| "Ciphertext exceeds u32::MAX bytes".to_string())?,
            pbData: ciphertext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| format!("DPAPI CryptUnprotectData failed: {e}"))?;
        }

        let result = unsafe {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData as *mut core::ffi::c_void)));
        }
        Ok(result)
    }
}

#[cfg(target_os = "windows")]
pub use win::{protect, unprotect};

#[cfg(not(target_os = "windows"))]
pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    Ok(plaintext.to_vec())
}

#[cfg(not(target_os = "windows"))]
pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    Ok(ciphertext.to_vec())
}
