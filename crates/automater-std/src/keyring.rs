//! OS credential vault replacing `keyring`.
//!
//! - Windows: `CredReadW` / `CredWriteW` / `CredDeleteW` (`CRED_TYPE_GENERIC`)
//! - Apple (`macOS`/`iOS`): `Security.framework` (`SecItemAdd` / `SecItemCopyMatching` / `SecItemUpdate` / `SecItemDelete`)
//! - Linux: D-Bus Secret Service (`org.freedesktop.secrets`) over `crate::dbus` Unix socket
//! - Android: fail-closed unless an `AndroidVaultBackend` is registered at runtime

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Error {
    NoEntry,
    Ambiguous,
    BadEncoding(Vec<u8>),
    TooLong(String, u32),
    Invalid(String, String),
    NoStorageAccess(String),
    /// Linux: the person has to unlock the password store first.
    Locked,
    /// Linux: there is no password store yet, and the person did not make one when asked.
    NoStore,
    PlatformFailure(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEntry => write!(f, "No matching entry found in secure storage"),
            Self::Ambiguous => write!(f, "Multiple matching entries found in secure storage"),
            Self::BadEncoding(_) => write!(f, "Stored credential is not valid UTF-8"),
            Self::TooLong(attr, max) => write!(f, "Attribute `{attr}` exceeds max length {max}"),
            Self::Invalid(attr, msg) => write!(f, "Invalid `{attr}`: {msg}"),
            Self::NoStorageAccess(m) => write!(f, "Secure storage unavailable: {m}"),
            Self::Locked => write!(f, "The password store is locked"),
            // Read by the person who is signing in.
            Self::NoStore => write!(f, "Your computer needs a password store to keep you signed in. Choose a password for it when your computer asks, then sign in again."),
            Self::PlatformFailure(m) => write!(f, "OS credential vault error: {m}"),
        }
    }
}

impl Error {
    /// Extract trailing negative/positive OS error code from platform error strings
    /// such as `"SecItemCopyMatching failed: -25308"`.
    pub fn os_code(&self) -> Option<i32> {
        match self {
            Self::PlatformFailure(msg) | Self::NoStorageAccess(msg) => {
                let tail = msg.rsplit(':').next()?.trim();
                tail.parse::<i32>().ok()
            }
            _ => None,
        }
    }
}

impl std::error::Error for Error {}

pub trait AndroidVaultBackend: Send + Sync {
    fn get_secret(&self, service: &str, user: &str) -> Result<Vec<u8>>;
    fn set_secret(&self, service: &str, user: &str, secret: &[u8]) -> Result<()>;
    fn delete_credential(&self, service: &str, user: &str) -> Result<()>;
}

static ANDROID_BACKEND: OnceLock<Box<dyn AndroidVaultBackend>> = OnceLock::new();

pub fn register_android_backend(backend: Box<dyn AndroidVaultBackend>) -> bool {
    ANDROID_BACKEND.set(backend).is_ok()
}

/// The person started something that needs the vault, such as signing in or saving a key: show
/// its dialog again even if they closed it before. Only Linux password stores have one.
pub fn ask_to_unlock_again() {
    #[cfg(target_os = "linux")]
    platform::ask_to_unlock_again();
}

/// The person signs in: like [`ask_to_unlock_again`], and shows the dialog now, with time to look
/// up the password or choose one. If that fails, so does the next read or save, with the reason.
pub fn open_for_sign_in() {
    #[cfg(target_os = "linux")]
    let _ = platform::open_for_sign_in();
}

pub mod credential {
    use std::any::Any;
    use super::Result;

    pub trait CredentialApi: Send + Sync {
        fn set_password(&self, password: &str) -> Result<()>;
        fn get_password(&self) -> Result<String>;
        fn delete_password(&self) -> Result<()>;
        fn as_any(&self) -> &dyn Any;
    }

    pub type Credential = dyn CredentialApi;

    impl Credential {
        pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
            self.as_any().downcast_ref::<T>()
        }
    }

    pub trait CredentialBuilderApi: Send + Sync {
        fn build(&self, target: Option<&str>, service: &str, user: &str) -> Result<Box<Credential>>;
        fn as_any(&self) -> &dyn Any;
    }

    pub type CredentialBuilder = dyn CredentialBuilderApi;
}

static DEFAULT_BUILDER: std::sync::RwLock<Option<std::sync::Arc<credential::CredentialBuilder>>> =
    std::sync::RwLock::new(None);

pub fn set_default_credential_builder(builder: Box<credential::CredentialBuilder>) {
    *DEFAULT_BUILDER.write().unwrap_or_else(|e| e.into_inner()) = Some(std::sync::Arc::from(builder));
}

pub fn default_credential_builder() -> Box<credential::CredentialBuilder> {
    struct NativeBuilder;
    impl credential::CredentialBuilderApi for NativeBuilder {
        fn build(
            &self,
            target: Option<&str>,
            service: &str,
            user: &str,
        ) -> Result<Box<credential::Credential>> {
            let e = match target {
                Some(t) => Entry::new_with_target(t, service, user)?,
                None => Entry::new(service, user)?,
            };
            Ok(Box::new(e))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    Box::new(NativeBuilder)
}

impl credential::CredentialApi for Entry {
    fn set_password(&self, password: &str) -> Result<()> {
        self.set_password(password)
    }
    fn get_password(&self) -> Result<String> {
        self.get_password()
    }
    fn delete_password(&self) -> Result<()> {
        self.delete_password()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[derive(Clone)]
pub struct Entry {
    target: Option<String>,
    service: String,
    user: String,
    mock: Option<std::sync::Arc<Mutex<BTreeMap<(String, String), Vec<u8>>>>>,
    custom: Option<std::sync::Arc<credential::Credential>>,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("target", &self.target)
            .field("service", &self.service)
            .field("user", &self.user)
            .finish()
    }
}

impl Entry {
    pub fn new(service: &str, user: &str) -> Result<Self> {
        if service.is_empty() || user.is_empty() {
            return Err(Error::Invalid(
                "service/user".into(),
                "must be non-empty".into(),
            ));
        }
        if let Some(builder) = DEFAULT_BUILDER
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let cred = builder.build(None, service, user)?;
            return Ok(Self::new_with_credential(cred));
        }
        #[cfg(windows)]
        {
            let cred = Box::new(windows::WinCredential::new(None, service, user)?);
            return Ok(Self {
                target: None,
                service: service.to_string(),
                user: user.to_string(),
                mock: None,
                custom: Some(std::sync::Arc::from(cred as Box<credential::Credential>)),
            });
        }
        #[cfg(not(windows))]
        Ok(Self {
            target: None,
            service: service.to_string(),
            user: user.to_string(),
            mock: None,
            custom: None,
        })
    }

    pub fn new_with_target(target: &str, service: &str, user: &str) -> Result<Self> {
        if service.is_empty() || user.is_empty() {
            return Err(Error::Invalid("service/user".into(), "must be non-empty".into()));
        }
        if let Some(builder) = DEFAULT_BUILDER
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let cred = builder.build(Some(target), service, user)?;
            return Ok(Self::new_with_credential(cred));
        }
        #[cfg(windows)]
        {
            let cred = Box::new(windows::WinCredential::new(Some(target), service, user)?);
            return Ok(Self {
                target: Some(target.to_string()),
                service: service.to_string(),
                user: user.to_string(),
                mock: None,
                custom: Some(std::sync::Arc::from(cred as Box<credential::Credential>)),
            });
        }
        #[cfg(not(windows))]
        Ok(Self {
            target: Some(target.to_string()),
            service: service.to_string(),
            user: user.to_string(),
            mock: None,
            custom: None,
        })
    }

    pub fn get_credential(&self) -> &credential::Credential {
        match &self.custom {
            Some(c) => c.as_ref(),
            None => self,
        }
    }

    pub fn new_with_credential(cred: Box<credential::Credential>) -> Self {
        Self {
            target: None,
            service: String::new(),
            user: String::new(),
            mock: None,
            custom: Some(std::sync::Arc::from(cred)),
        }
    }

    /// Create an isolated in-memory vault entry (deterministic testing without OS daemon).
    pub fn new_in_memory(
        store: std::sync::Arc<Mutex<BTreeMap<(String, String), Vec<u8>>>>,
        service: &str,
        user: &str,
    ) -> Result<Self> {
        if service.is_empty() || user.is_empty() {
            return Err(Error::Invalid("service/user".into(), "must be non-empty".into()));
        }
        Ok(Self {
            target: None,
            service: service.to_string(),
            user: user.to_string(),
            mock: Some(store),
            custom: None,
        })
    }

    pub fn set_password(&self, password: &str) -> Result<()> {
        if let Some(c) = &self.custom {
            return c.set_password(password);
        }
        self.set_secret(password.as_bytes())
    }

    pub fn get_password(&self) -> Result<String> {
        if let Some(c) = &self.custom {
            return c.get_password();
        }
        let bytes = self.get_secret()?;
        match String::from_utf8(bytes) {
            Ok(s) => Ok(s),
            Err(err) => {
                let mut raw = err.into_bytes();
                let bad = raw.clone();
                crate::zeroize::Zeroize::zeroize(&mut raw);
                Err(Error::BadEncoding(bad))
            }
        }
    }

    pub fn set_secret(&self, secret: &[u8]) -> Result<()> {
        if let Some(store) = &self.mock {
            let mut g = store.lock().unwrap();
            g.insert((self.service.clone(), self.user.clone()), secret.to_vec());
            return Ok(());
        }
        platform::set_secret(self.target.as_deref(), &self.service, &self.user, secret)
    }

    pub fn get_secret(&self) -> Result<Vec<u8>> {
        if let Some(store) = &self.mock {
            let g = store.lock().unwrap();
            return g
                .get(&(self.service.clone(), self.user.clone()))
                .cloned()
                .ok_or(Error::NoEntry);
        }
        platform::get_secret(self.target.as_deref(), &self.service, &self.user)
    }

    pub fn delete_credential(&self) -> Result<()> {
        if let Some(c) = &self.custom {
            return c.delete_password();
        }
        if let Some(store) = &self.mock {
            let mut g = store.lock().unwrap();
            if g.remove(&(self.service.clone(), self.user.clone())).is_some() {
                return Ok(());
            } else {
                return Err(Error::NoEntry);
            }
        }
        platform::delete_credential(self.target.as_deref(), &self.service, &self.user)
    }

    pub fn delete_password(&self) -> Result<()> {
        self.delete_credential()
    }
}

#[cfg(windows)]
pub mod windows {
    use super::credential::{Credential, CredentialApi, CredentialBuilder, CredentialBuilderApi};
    use super::{platform, Error, Result};
    use std::any::Any;

    #[derive(Clone, Debug)]
    pub struct WinCredential {
        pub target_name: String,
        service: String,
        user: String,
        target: Option<String>,
    }

    impl WinCredential {
        pub fn new(target: Option<&str>, service: &str, user: &str) -> Result<Self> {
            if service.is_empty() || user.is_empty() {
                return Err(Error::Invalid(
                    "service/user".into(),
                    "must be non-empty".into(),
                ));
            }
            let target_name = match target {
                Some(t) if !t.is_empty() => t.to_string(),
                _ => format!("{user}.{service}"),
            };
            Ok(Self {
                target_name,
                service: service.to_string(),
                user: user.to_string(),
                target: target.map(|s| s.to_string()),
            })
        }
    }

    impl CredentialApi for WinCredential {
        fn set_password(&self, password: &str) -> Result<()> {
            let mut encoded = super::encode_win32_password_utf16le(password);
            let res = platform::set_secret(
                self.target.as_deref(),
                &self.service,
                &self.user,
                &encoded,
            );
            crate::zeroize::Zeroize::zeroize(&mut encoded);
            res
        }

        fn get_password(&self) -> Result<String> {
            let bytes = platform::get_secret(
                self.target.as_deref(),
                &self.service,
                &self.user,
            )?;
            super::decode_win32_password(bytes)
        }

        fn delete_password(&self) -> Result<()> {
            platform::delete_credential(self.target.as_deref(), &self.service, &self.user)
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    pub fn default_credential_builder() -> Box<CredentialBuilder> {
        struct WinBuilder;
        impl CredentialBuilderApi for WinBuilder {
            fn build(
                &self,
                target: Option<&str>,
                service: &str,
                user: &str,
            ) -> Result<Box<Credential>> {
                Ok(Box::new(WinCredential::new(target, service, user)?))
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
        Box::new(WinBuilder)
    }
}

#[cfg(windows)]
mod platform {
    use super::{Error, Result};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_ENTERPRISE,
        CRED_TYPE_GENERIC,
    };

    fn target_name(target: Option<&str>, service: &str, user: &str) -> Vec<u16> {
        let full = match target {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => format!("{user}.{service}"),
        };
        full.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn set_secret(
        target: Option<&str>,
        service: &str,
        user: &str,
        secret: &[u8],
    ) -> Result<()> {
        if secret.len() > 2560 {
            return Err(Error::TooLong("secret".into(), 2560));
        }
        let mut t = target_name(target, service, user);
        let mut u: Vec<u16> = user.encode_utf16().chain(std::iter::once(0)).collect();
        let mut blob = secret.to_vec();
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: t.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: unsafe { std::mem::zeroed() },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_ENTERPRISE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: std::ptr::null_mut(),
            UserName: u.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        crate::zeroize::Zeroize::zeroize(&mut blob);
        crate::zeroize::Zeroize::zeroize(&mut u);
        crate::zeroize::Zeroize::zeroize(&mut t);
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(Error::PlatformFailure(format!("CredWriteW failed: {err}")));
        }
        Ok(())
    }

    pub(super) fn get_secret(
        target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<Vec<u8>> {
        let mut t = target_name(target, service, user);
        let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
        let ok = unsafe { CredReadW(t.as_ptr(), CRED_TYPE_GENERIC, 0, &mut pcred) };
        crate::zeroize::Zeroize::zeroize(&mut t);
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Err(Error::NoEntry);
            }
            return Err(Error::PlatformFailure(format!("CredReadW failed: {err}")));
        }
        let bytes = unsafe {
            let cred = &*pcred;
            if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                let len = cred.CredentialBlobSize as usize;
                let out = std::slice::from_raw_parts(cred.CredentialBlob, len).to_vec();
                for i in 0..len {
                    std::ptr::write_volatile(cred.CredentialBlob.add(i), 0u8);
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                out
            }
        };
        unsafe { CredFree(pcred.cast()) };
        Ok(bytes)
    }

    pub(super) fn delete_credential(
        target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<()> {
        let mut t = target_name(target, service, user);
        let ok = unsafe { CredDeleteW(t.as_ptr(), CRED_TYPE_GENERIC, 0) };
        crate::zeroize::Zeroize::zeroize(&mut t);
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Err(Error::NoEntry);
            }
            return Err(Error::PlatformFailure(format!("CredDeleteW failed: {err}")));
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod macos {
    use super::credential::{Credential, CredentialApi, CredentialBuilder, CredentialBuilderApi};
    use super::{platform, Error, Result};
    use std::any::Any;

    #[derive(Clone, Debug)]
    pub struct MacCredential {
        target: Option<String>,
        service: String,
        user: String,
    }

    impl MacCredential {
        pub fn new_with_target(target: Option<&str>, service: &str, user: &str) -> Result<Self> {
            if service.is_empty() || user.is_empty() {
                return Err(Error::Invalid(
                    "service/user".into(),
                    "must be non-empty".into(),
                ));
            }
            Ok(Self {
                target: target.map(|s| s.to_string()),
                service: service.to_string(),
                user: user.to_string(),
            })
        }
    }

    impl CredentialApi for MacCredential {
        fn set_password(&self, password: &str) -> Result<()> {
            platform::set_secret(
                self.target.as_deref(),
                &self.service,
                &self.user,
                password.as_bytes(),
            )
        }

        fn get_password(&self) -> Result<String> {
            let bytes = platform::get_secret(
                self.target.as_deref(),
                &self.service,
                &self.user,
            )?;
            match String::from_utf8(bytes) {
                Ok(s) => Ok(s),
                Err(err) => {
                    let mut raw = err.into_bytes();
                    let bad = raw.clone();
                    crate::zeroize::Zeroize::zeroize(&mut raw);
                    Err(Error::BadEncoding(bad))
                }
            }
        }

        fn delete_password(&self) -> Result<()> {
            platform::delete_credential(self.target.as_deref(), &self.service, &self.user)
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    pub fn default_credential_builder() -> Box<CredentialBuilder> {
        struct MacBuilder;
        impl CredentialBuilderApi for MacBuilder {
            fn build(
                &self,
                target: Option<&str>,
                service: &str,
                user: &str,
            ) -> Result<Box<Credential>> {
                Ok(Box::new(MacCredential::new_with_target(
                    target, service, user,
                )?))
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
        Box::new(MacBuilder)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod platform {
    use super::{Error, Result};
    use core::ffi::{c_char, c_void};

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFMutableDictionaryRef = *mut c_void;
    type CFDictionaryRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type OSStatus = i32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external: u8,
        ) -> CFStringRef;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDictionaryCreateMutable(
            alloc: CFAllocatorRef,
            capacity: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFMutableDictionaryRef;
        fn CFDictionarySetValue(dict: CFMutableDictionaryRef, key: *const c_void, value: *const c_void);
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecValueData: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecMatchLimit: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemUpdate(query: CFDictionaryRef, attributes_to_update: CFDictionaryRef) -> OSStatus;
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
    }

    struct CfOwn(CFTypeRef);
    impl Drop for CfOwn {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_str(s: &str) -> CfOwn {
        let p = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                s.as_ptr(),
                s.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        CfOwn(p)
    }

    fn base_query(service: &str, user: &str) -> (CfOwn, CfOwn, CfOwn) {
        let svc = cf_str(service);
        let usr = cf_str(user);
        let dict = unsafe {
            CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                8,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        unsafe {
            CFDictionarySetValue(dict, kSecClass, kSecClassGenericPassword);
            CFDictionarySetValue(dict, kSecAttrService, svc.0);
            CFDictionarySetValue(dict, kSecAttrAccount, usr.0);
        }
        (CfOwn(dict.cast()), svc, usr)
    }

    pub(super) fn set_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
        secret: &[u8],
    ) -> Result<()> {
        let (query, _s, _u) = base_query(service, user);
        let data = unsafe { CFDataCreate(kCFAllocatorDefault, secret.as_ptr(), secret.len() as isize) };
        let data_own = CfOwn(data);
        let update = unsafe {
            CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        let update_own = CfOwn(update.cast());
        unsafe {
            CFDictionarySetValue(update, kSecValueData, data_own.0);
        }

        let mut add_dict = unsafe {
            CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                6,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        let add_own = CfOwn(add_dict.cast());
        unsafe {
            CFDictionarySetValue(add_dict, kSecClass, kSecClassGenericPassword);
            CFDictionarySetValue(add_dict, kSecAttrService, _s.0);
            CFDictionarySetValue(add_dict, kSecAttrAccount, _u.0);
            CFDictionarySetValue(add_dict, kSecValueData, data_own.0);
        }
        let _ = (&mut add_dict, &update_own);
        let status = unsafe { SecItemAdd(add_own.0, std::ptr::null_mut()) };
        if status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if status == ERR_SEC_DUPLICATE_ITEM {
            let st2 = unsafe { SecItemUpdate(query.0, update_own.0) };
            if st2 == ERR_SEC_SUCCESS {
                return Ok(());
            }
            return Err(Error::PlatformFailure(format!("SecItemUpdate failed: {st2}")));
        }
        Err(Error::PlatformFailure(format!("SecItemAdd failed: {status}")))
    }

    pub(super) fn get_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<Vec<u8>> {
        let (query, _s, _u) = base_query(service, user);
        unsafe {
            CFDictionarySetValue(query.0 as CFMutableDictionaryRef, kSecReturnData, kCFBooleanTrue);
            CFDictionarySetValue(query.0 as CFMutableDictionaryRef, kSecMatchLimit, kSecMatchLimitOne);
        }
        let mut result: CFTypeRef = std::ptr::null();
        let status = unsafe { SecItemCopyMatching(query.0, &mut result) };
        if status == ERR_SEC_ITEM_NOT_FOUND {
            return Err(Error::NoEntry);
        }
        if status != ERR_SEC_SUCCESS || result.is_null() {
            return Err(Error::PlatformFailure(format!(
                "SecItemCopyMatching failed: {status}"
            )));
        }
        let res_own = CfOwn(result);
        let len = unsafe { CFDataGetLength(res_own.0) } as usize;
        let ptr = unsafe { CFDataGetBytePtr(res_own.0) };
        let bytes = if ptr.is_null() || len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()
        };
        let _ = core::mem::size_of::<c_char>();
        Ok(bytes)
    }

    pub(super) fn delete_credential(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<()> {
        let (query, _s, _u) = base_query(service, user);
        let status = unsafe { SecItemDelete(query.0) };
        if status == ERR_SEC_ITEM_NOT_FOUND {
            return Err(Error::NoEntry);
        }
        if status != ERR_SEC_SUCCESS {
            return Err(Error::PlatformFailure(format!("SecItemDelete failed: {status}")));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Error, Result};
    use crate::dbus::{Connection, DbusError, Value};
    use std::ops::{Deref, DerefMut};
    use std::sync::{mpsc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    const DEST: &str = "org.freedesktop.secrets";
    const SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
    const ERR_IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";
    const BUS: &str = "org.freedesktop.DBus";
    const BUS_PATH: &str = "/org/freedesktop/DBus";
    const KEEPASSXC: &str = "org.keepassxc.KeePassXC.MainWindow";

    /// The dialog stays open until the person answers it, but callers stop waiting after this:
    /// Lite gives a request to Core 30 s, and its status polls must not pile up behind a dialog
    /// that nobody answers.
    #[cfg(not(test))]
    const PATIENCE: Duration = Duration::from_secs(25);
    #[cfg(test)]
    const PATIENCE: Duration = Duration::from_millis(500);

    /// Someone who signs in may have to look up the password, or choose one. Lite gives those
    /// requests to Core 300 s.
    #[cfg(not(test))]
    const SIGN_IN_PATIENCE: Duration = Duration::from_secs(180);
    #[cfg(test)]
    const SIGN_IN_PATIENCE: Duration = Duration::from_millis(3000);

    /// This process shows one dialog at a time, however many callers need the store.
    enum Dialog {
        Closed,
        Open(Instant),
        /// The person closed it: only what they start themselves asks again.
        Declined,
    }

    struct Store {
        dialog: Dialog,
        /// The process keeps one connection, because KeePassXC grants access per connection.
        conn: Option<Connection>,
        conn_in_use: bool,
    }

    static STORE: Mutex<Store> =
        Mutex::new(Store { dialog: Dialog::Closed, conn: None, conn_in_use: false });
    static CHANGED: Condvar = Condvar::new();

    fn store() -> MutexGuard<'static, Store> {
        STORE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for a change, or give up once `patience` has passed since `since`.
    fn wait(
        state: MutexGuard<'static, Store>,
        since: Instant,
        patience: Duration,
    ) -> Result<MutexGuard<'static, Store>> {
        let left = patience.saturating_sub(since.elapsed());
        if left.is_zero() {
            return Err(Error::Locked);
        }
        Ok(CHANGED.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0)
    }

    fn finish_dialog(outcome: Dialog) {
        store().dialog = outcome;
        CHANGED.notify_all();
    }

    pub(super) fn ask_to_unlock_again() {
        let mut state = store();
        state.dialog = match state.dialog {
            Dialog::Open(_) => Dialog::Open(Instant::now()),
            Dialog::Closed | Dialog::Declined => Dialog::Closed,
        };
    }

    pub(super) fn open_for_sign_in() -> Result<()> {
        ask_to_unlock_again();
        let mut client = Client::take(SIGN_IN_PATIENCE, false)?;
        match default_collection(&mut client)?.as_str() {
            "/" => create_store(client),
            collection => unlock(client, collection, true),
        }
        .map(drop)
    }

    fn failure(error: DbusError) -> Error {
        Error::PlatformFailure(error.to_string())
    }

    /// One read or save, on the connection the process keeps, or on one of its own while a
    /// dialog has that one.
    struct Client {
        conn: Option<Connection>,
        kept: bool,
        session: Option<String>,
        patience: Duration,
    }

    impl Client {
        fn connect() -> Result<Self> {
            Self::take(PATIENCE, true)
        }

        fn take(patience: Duration, own_while_dialog: bool) -> Result<Self> {
            let start = Instant::now();
            let mut state = store();
            while state.conn_in_use {
                let since = match state.dialog {
                    Dialog::Open(_) if own_while_dialog => break,
                    Dialog::Open(since) => since,
                    Dialog::Closed | Dialog::Declined => start,
                };
                state = wait(state, since, patience)?;
            }
            let kept = !state.conn_in_use;
            let conn = if kept { state.conn.take() } else { None };
            state.conn_in_use = true;
            drop(state);
            let mut client = Self { conn, kept, session: None, patience };
            let works = client.conn.as_mut().is_some_and(|conn| {
                let works = conn.call_method(BUS, BUS_PATH, BUS, "GetId", &[]).is_ok();
                conn.forget_signals();
                works
            });
            if !works {
                let conn = Connection::session().map_err(|e| Error::NoStorageAccess(e.to_string()))?;
                client.conn = Some(conn);
            }
            Ok(client)
        }

        fn session(&mut self) -> Result<String> {
            if let Some(session) = &self.session {
                return Ok(session.clone());
            }
            let session = open_plain_session(self)?;
            self.session = Some(session.clone());
            Ok(session)
        }
    }

    impl Deref for Client {
        type Target = Connection;
        fn deref(&self) -> &Connection {
            self.conn.as_ref().expect("connected until dropped")
        }
    }

    impl DerefMut for Client {
        fn deref_mut(&mut self) -> &mut Connection {
            self.conn.as_mut().expect("connected until dropped")
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            if !self.kept {
                return;
            }
            if let (Some(conn), Some(session)) = (&mut self.conn, &self.session) {
                let _ = conn.call_method_noreply(DEST, session, SESSION_IFACE, "Close", &[]);
            }
            let mut state = store();
            (state.conn, state.conn_in_use) = (self.conn.take(), false);
            CHANGED.notify_all();
        }
    }

    /// The prompt in a reply, if the store needs an answer first ("/" means it does not).
    fn prompt_path(reply: Option<&Value>) -> Option<String> {
        match reply {
            Some(Value::ObjectPath(path)) if path != "/" => Some(path.clone()),
            _ => None,
        }
    }

    /// Wait for the person to answer the prompt `request` returns, if any. A caller that stopped
    /// waiting does not get the client back, so nothing it wanted to store is written behind its
    /// back.
    fn ask(
        mut client: Client,
        quiet_once_declined: bool,
        request: impl Fn(&mut Connection) -> Result<Option<String>> + Send + 'static,
    ) -> Result<Client> {
        let patience = client.patience;
        let mut state = store();
        while let Dialog::Open(since) = state.dialog {
            state = wait(state, since, patience)?;
        }
        if quiet_once_declined && matches!(state.dialog, Dialog::Declined) {
            return Err(Error::Locked);
        }
        state.dialog = Dialog::Closed;
        let Some(prompt) = request(&mut client)? else {
            return Ok(client);
        };
        state.dialog = Dialog::Open(Instant::now());
        drop(state);
        CHANGED.notify_all();
        let (done, answer) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("keyring-dialog".into())
            .spawn(move || {
                let result = run_prompt(&mut client, &prompt, request).map(|()| client);
                finish_dialog(if result.is_ok() { Dialog::Closed } else { Dialog::Declined });
                let _ = done.send(result);
            });
        if thread.is_err() {
            finish_dialog(Dialog::Closed);
        }
        answer.recv_timeout(patience).unwrap_or(Err(Error::Locked))
    }

    fn run_prompt(
        conn: &mut Connection,
        prompt: &str,
        request: impl Fn(&mut Connection) -> Result<Option<String>>,
    ) -> Result<()> {
        let rules = [
            format!("type='signal',interface='{PROMPT_IFACE}',path='{prompt}'"),
            // The dialog dies with the store, and nothing would answer us.
            format!("type='signal',sender='{BUS}',member='NameOwnerChanged',arg0='{DEST}'"),
            // Another program can make or unlock the store while the dialog is open.
            format!("type='signal',interface='{SERVICE_IFACE}'"),
        ]
        .map(|rule| [Value::String(rule)]);
        for rule in &rules {
            conn.call_method(BUS, BUS_PATH, BUS, "AddMatch", rule).map_err(failure)?;
        }
        let answer = wait_for_answer(conn, prompt, request);
        for rule in &rules {
            let _ = conn.call_method(BUS, BUS_PATH, BUS, "RemoveMatch", rule);
        }
        conn.forget_signals();
        answer
    }

    fn wait_for_answer(
        conn: &mut Connection,
        prompt: &str,
        request: impl Fn(&mut Connection) -> Result<Option<String>>,
    ) -> Result<()> {
        conn.call_method(DEST, prompt, PROMPT_IFACE, "Prompt", &[Value::String(String::new())])
            .map_err(failure)?;
        loop {
            let signal = conn.read_next().map_err(failure)?;
            match signal.member.as_deref() {
                Some("Completed") if signal.path.as_deref() == Some(prompt) => {
                    return match signal.body.first() {
                        Some(Value::Bool(false)) => Ok(()),
                        _ => Err(Error::Locked),
                    };
                }
                Some("NameOwnerChanged") => return Err(Error::Locked),
                // Nothing left to ask, and GNOME Keyring never answers us then. Its dialog stays
                // open: `Dismiss` crashes GNOME Keyring 40.
                Some("CollectionCreated" | "CollectionChanged") if request(conn) == Ok(None) => return Ok(()),
                _ => {}
            }
        }
    }

    /// KDE Wallet counts as locked here even after log-in opened it; then this shows no dialog.
    fn unlock(mut client: Client, object: &str, quiet_once_declined: bool) -> Result<Client> {
        if !client.kept {
            client = Client::take(client.patience, false)?;
        }
        let objects = [Value::Array("o".into(), vec![Value::ObjectPath(object.into())])];
        ask(client, quiet_once_declined, move |conn| {
            let reply = conn
                .call_method(DEST, SERVICE_PATH, SERVICE_IFACE, "Unlock", &objects)
                .map_err(failure)?;
            Ok(prompt_path(reply.get(1)))
        })
    }

    fn property(conn: &mut Connection, path: &str, iface: &str, name: &str) -> Option<Value> {
        let property = [iface, name].map(|part| Value::String(part.into()));
        let reply = conn.call_method(DEST, path, "org.freedesktop.DBus.Properties", "Get", &property);
        match reply.ok()?.pop()? {
            Value::Variant(value) => Some(*value),
            _ => None,
        }
    }

    fn is_locked(conn: &mut Connection, collection: &str) -> bool {
        property(conn, collection, COLLECTION_IFACE, "Locked") == Some(Value::Bool(true))
    }

    /// Searching KeePassXC without an open database opens its unlock window every time, and finds
    /// nothing if the person closes it. So ask first, as the other stores do once something was
    /// found, and do not search where nothing is shared.
    fn open_before_search(mut client: Client, quiet_once_declined: bool) -> Result<Client> {
        let mut owner = |name: &str| {
            client.call_method(BUS, BUS_PATH, BUS, "GetNameOwner", &[Value::String(name.into())]).ok()
        };
        let keepassxc = owner(KEEPASSXC);
        if keepassxc.is_none() || keepassxc != owner(DEST) {
            return Ok(client);
        }
        let Some(Value::Array(_, all)) = property(&mut client, SERVICE_PATH, SERVICE_IFACE, "Collections") else {
            return Ok(client);
        };
        if all.is_empty() {
            return Err(Error::NoEntry);
        }
        // One open database is enough for it to search.
        if !all.iter().all(|path| matches!(path, Value::ObjectPath(path) if is_locked(&mut client, path))) {
            return Ok(client);
        }
        match default_collection(&mut client)?.as_str() {
            "/" => Ok(client),
            collection => unlock(client, collection, quiet_once_declined),
        }
    }

    fn default_collection(conn: &mut Connection) -> Result<String> {
        let alias = Value::String("default".into());
        let reply = conn
            .call_method(DEST, SERVICE_PATH, SERVICE_IFACE, "ReadAlias", &[alias])
            .map_err(failure)?;
        match reply.first() {
            Some(Value::ObjectPath(path)) => Ok(path.clone()),
            _ => Err(Error::PlatformFailure("invalid ReadAlias reply".into())),
        }
    }

    /// The store program asks for a new password and makes the store.
    fn create_store(client: Client) -> Result<Client> {
        ask(client, true, |conn| {
            // Another save may have made it while this one waited.
            if default_collection(conn)? != "/" {
                return Ok(None);
            }
            // KDE Wallet uses the name, and logging in to KDE opens only the wallet called this.
            let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("KDE"));
            let name = if kde { "kdewallet" } else { "Default keyring" };
            let label = (
                Value::String("org.freedesktop.Secret.Collection.Label".into()),
                Value::Variant(Box::new(Value::String(name.into()))),
            );
            let args = [
                Value::Dict("s".into(), "v".into(), vec![label]),
                Value::String("default".into()),
            ];
            let reply = conn
                .call_method(DEST, SERVICE_PATH, SERVICE_IFACE, "CreateCollection", &args)
                .map_err(failure)?;
            Ok(prompt_path(reply.get(1)))
        })
        .map_err(|error| if error == Error::Locked { Error::NoStore } else { error })
    }

    fn attrs_dict(service: &str, user: &str) -> Value {
        Value::Dict(
            "s".into(),
            "s".into(),
            vec![
                (Value::String("service".into()), Value::String(service.into())),
                (Value::String("username".into()), Value::String(user.into())),
            ],
        )
    }

    fn open_plain_session(conn: &mut Connection) -> Result<String> {
        let reply = conn
            .call_method(
                DEST,
                SERVICE_PATH,
                SERVICE_IFACE,
                "OpenSession",
                &[
                    Value::String("plain".into()),
                    Value::Variant(Box::new(Value::String(String::new()))),
                ],
            )
            .map_err(|e| Error::NoStorageAccess(e.to_string()))?;
        match reply.get(1) {
            Some(Value::ObjectPath(p)) => Ok(p.clone()),
            _ => Err(Error::PlatformFailure("invalid OpenSession reply".into())),
        }
    }

    /// Matching items, each with whether it is locked; the unlocked ones come first.
    fn search_items(
        conn: &mut Connection,
        service: &str,
        user: &str,
    ) -> Result<Vec<(String, bool)>> {
        let reply = conn
            .call_method(
                DEST,
                SERVICE_PATH,
                SERVICE_IFACE,
                "SearchItems",
                &[attrs_dict(service, user)],
            )
            .map_err(|e| Error::PlatformFailure(e.to_string()))?;
        let mut paths = Vec::new();
        for (arr, is_locked) in reply.iter().zip([false, true]) {
            if let Value::Array(_, items) = arr {
                for item in items {
                    if let Value::ObjectPath(p) = item {
                        paths.push((p.clone(), is_locked));
                    }
                }
            }
        }
        Ok(paths)
    }

    pub(super) fn set_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
        secret: &[u8],
    ) -> Result<()> {
        let props = Value::Dict(
            "s".into(),
            "v".into(),
            vec![
                (
                    Value::String("org.freedesktop.Secret.Item.Label".into()),
                    Value::Variant(Box::new(Value::String(format!("{service}:{user}")))),
                ),
                (
                    Value::String("org.freedesktop.Secret.Item.Attributes".into()),
                    Value::Variant(Box::new(attrs_dict(service, user))),
                ),
            ],
        );
        let create = |client: &mut Client| {
            let secret_struct = Value::Struct(vec![
                Value::ObjectPath(client.session()?),
                Value::Array("y".into(), Vec::new()),
                Value::Array("y".into(), secret.iter().copied().map(Value::Byte).collect()),
                Value::String("application/octet-stream".into()),
            ]);
            let args = [props.clone(), secret_struct, Value::Bool(true)];
            Ok(client.call_method(DEST, COLLECTION_PATH, COLLECTION_IFACE, "CreateItem", &args))
        };
        let mut client = Client::connect()?;
        // A locked or missing store stays quiet once declined: Core also saves things that
        // nobody waits for.
        let mut reply = create(&mut client)?;
        // Without a store, every program words this error differently.
        if reply.is_err() && default_collection(&mut client).as_deref() == Ok("/") {
            client = create_store(client)?;
            reply = create(&mut client)?;
        }
        if matches!(&reply, Err(DbusError::Remote { name, .. }) if name == ERR_IS_LOCKED) {
            let collection = default_collection(&mut client)?;
            client = unlock(client, &collection, true)?;
            reply = create(&mut client)?;
        }
        // KeePassXC stores nothing until its prompt has run, which unlocks a locked store too.
        if let Some(prompt) = prompt_path(reply.map_err(failure)?.get(1)) {
            let is_locked = is_locked(&mut client, COLLECTION_PATH);
            ask(client, is_locked, move |_| Ok(Some(prompt.clone())))?;
        }
        Ok(())
    }

    pub(super) fn get_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<Vec<u8>> {
        let mut client = open_before_search(Client::connect()?, true)?;
        let items = search_items(&mut client, service, user)?;
        let (item, is_locked) = items.into_iter().next().ok_or(Error::NoEntry)?;
        if is_locked {
            client = unlock(client, &item, true)?;
        }
        let session = client.session()?;
        let reply = client
            .call_method(
                DEST,
                &item,
                ITEM_IFACE,
                "GetSecret",
                &[Value::ObjectPath(session)],
            )
            .map_err(|e| Error::PlatformFailure(e.to_string()))?;
        if let Some(Value::Struct(fields)) = reply.first() {
            if let Some(Value::Array(_, bytes)) = fields.get(2) {
                return Ok(bytes
                    .iter()
                    .filter_map(|v| match v {
                        Value::Byte(b) => Some(*b),
                        _ => None,
                    })
                    .collect());
            }
        }
        Err(Error::PlatformFailure("malformed GetSecret reply".into()))
    }

    pub(super) fn delete_credential(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<()> {
        // Always asks: only a person removes something from a locked store.
        let mut client = open_before_search(Client::connect()?, false)?;
        let items = search_items(&mut client, service, user)?;
        if items.is_empty() {
            return Err(Error::NoEntry);
        }
        for (item, is_locked) in items {
            if is_locked {
                client = unlock(client, &item, false)?;
            }
            let reply = client
                .call_method(DEST, &item, ITEM_IFACE, "Delete", &[])
                .map_err(failure)?;
            if let Some(prompt) = prompt_path(reply.first()) {
                client = ask(client, false, move |_| Ok(Some(prompt.clone())))?;
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "android")]
mod platform {
    use super::{Error, Result, ANDROID_BACKEND};

    pub(super) fn set_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
        secret: &[u8],
    ) -> Result<()> {
        let backend = ANDROID_BACKEND
            .get()
            .ok_or_else(|| Error::NoStorageAccess("Android keyring backend not initialized".into()))?;
        backend.set_secret(service, user, secret)
    }

    pub(super) fn get_secret(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<Vec<u8>> {
        let backend = ANDROID_BACKEND
            .get()
            .ok_or_else(|| Error::NoStorageAccess("Android keyring backend not initialized".into()))?;
        backend.get_secret(service, user)
    }

    pub(super) fn delete_credential(
        _target: Option<&str>,
        service: &str,
        user: &str,
    ) -> Result<()> {
        let backend = ANDROID_BACKEND
            .get()
            .ok_or_else(|| Error::NoStorageAccess("Android keyring backend not initialized".into()))?;
        backend.delete_credential(service, user)
    }
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android"
)))]
mod platform {
    use super::{Error, Result};
    pub(super) fn set_secret(_: Option<&str>, _: &str, _: &str, _: &[u8]) -> Result<()> {
        Err(Error::NoStorageAccess("unsupported platform".into()))
    }
    pub(super) fn get_secret(_: Option<&str>, _: &str, _: &str) -> Result<Vec<u8>> {
        Err(Error::NoStorageAccess("unsupported platform".into()))
    }
    pub(super) fn delete_credential(_: Option<&str>, _: &str, _: &str) -> Result<()> {
        Err(Error::NoStorageAccess("unsupported platform".into()))
    }
}

#[cfg(any(windows, test))]
fn encode_win32_password_utf16le(password: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(password.len().saturating_mul(2));
    for unit in password.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[cfg(any(windows, test))]
fn decode_win32_password(mut bytes: Vec<u8>) -> Result<String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if bytes.len() % 2 == 0 {
        let mut units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let decoded = String::from_utf16(&units);
        crate::zeroize::Zeroize::zeroize(&mut units);
        if let Ok(s) = decoded {
            crate::zeroize::Zeroize::zeroize(&mut bytes);
            return Ok(s);
        }
    }
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(err) => {
            let mut raw = err.into_bytes();
            let bad = raw.clone();
            crate::zeroize::Zeroize::zeroize(&mut raw);
            Err(Error::BadEncoding(bad))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::dbus::Value;
    use std::sync::Arc;

    #[test]
    fn in_memory_vault_crud_roundtrip() {
        let store = Arc::new(Mutex::new(BTreeMap::new()));
        let entry = Entry::new_in_memory(store, "ai.automater.test", "alice").unwrap();
        assert_eq!(entry.get_password(), Err(Error::NoEntry));
        entry.set_password("top-secret-token").unwrap();
        assert_eq!(entry.get_password().unwrap(), "top-secret-token");
        entry.delete_credential().unwrap();
        assert_eq!(entry.get_secret(), Err(Error::NoEntry));
    }

    #[test]
    fn windows_password_codec_matches_keyring_2_3_utf16le_with_utf8_fallback() {
        for sample in ["", "secret-token-123", "pa$$w0rd-🔑-笑"] {
            let mut expected_le = Vec::new();
            for u in sample.encode_utf16() {
                expected_le.extend_from_slice(&u.to_le_bytes());
            }
            let encoded = encode_win32_password_utf16le(sample);
            assert_eq!(encoded, expected_le);
            assert_eq!(decode_win32_password(encoded).unwrap(), sample);
        }

        // Odd-length legacy/dev UTF-8 blob falls back cleanly to UTF-8
        assert_eq!(decode_win32_password(b"abc".to_vec()).unwrap(), "abc");
        // Even-length blob with lone UTF-16 surrogate (0xD800) fails UTF-16 and checks UTF-8
        let invalid_both = vec![0x00, 0xD8];
        assert!(matches!(
            decode_win32_password(invalid_both),
            Err(Error::BadEncoding(_))
        ));
    }

    /// A password store on a bus of its own, made and unlocked by answering its dialog.
    #[cfg(target_os = "linux")]
    struct FakeStore {
        exists: bool,
        locked: bool,
        secret: Option<Value>,
        dialogs: usize,
        /// An item is only saved by its prompt, which also unlocks the store. Every connection has
        /// to ask for access to an item it did not save, and again after a restart.
        keepassxc: bool,
        restarts: usize,
    }

    /// `answers` is what the person does with each dialog: `true` types the password.
    #[cfg(target_os = "linux")]
    fn serve_fake_store(
        mut client: std::os::unix::net::UnixStream,
        store: Arc<Mutex<FakeStore>>,
        answers: Arc<Mutex<std::sync::mpsc::Receiver<bool>>>,
    ) {
        use crate::dbus::{encode_error_reply, encode_method_reply, encode_signal, read_message};
        use std::io::{Read, Write};
        let path = |path: &str| Value::ObjectPath(path.into());
        let read_line = |client: &mut std::os::unix::net::UnixStream| {
            let mut byte = [0u8];
            while byte != *b"\n" {
                client.read_exact(&mut byte).unwrap();
            }
        };
        read_line(&mut client); // AUTH
        client.write_all(b"OK 1\r\n").unwrap();
        read_line(&mut client); // BEGIN
        let mut unsaved = None;
        let mut access = None;
        while let Ok(call) = read_message(&mut client) {
            let mut state = store.lock().unwrap();
            let no_access = state.keepassxc && access != Some(state.restarts);
            let wants_item = format!("{:?}", call.body).contains("/item");
            let found = |locked: bool| {
                let here = state.secret.is_some() && (state.locked || no_access) == locked;
                Value::Array("o".into(), here.then(|| path("/item")).into_iter().collect())
            };
            let body = match call.member.as_deref().unwrap() {
                "Hello" => vec![Value::String(":1.1".into())],
                "AddMatch" | "RemoveMatch" | "GetId" | "Close" => vec![],
                "GetNameOwner" if state.keepassxc => vec![Value::String(":1.2".into())],
                "GetNameOwner" => vec![call.body[0].clone()],
                "OpenSession" => vec![Value::Variant(Box::new(Value::String("".into()))), path("/s")],
                "SearchItems" => {
                    let opens_window = state.keepassxc && (state.locked || !state.exists);
                    assert!(!opens_window, "KeePassXC would open a window of its own");
                    vec![found(false), found(true)]
                }
                "ReadAlias" => vec![path(if state.exists { "/login" } else { "/" })],
                "CreateCollection" => {
                    let label = Value::Variant(Box::new(Value::String("kdewallet".into())));
                    let key = Value::String("org.freedesktop.Secret.Collection.Label".into());
                    let props = Value::Dict("s".into(), "v".into(), vec![(key, label)]);
                    assert_eq!(call.body, [props, Value::String("default".into())]);
                    vec![path("/"), path("/prompt")]
                }
                "Unlock" => {
                    let asks = state.locked || (wants_item && no_access);
                    vec![found(false), path(if asks { "/prompt" } else { "/" })]
                }
                "Prompt" => {
                    state.dialogs += 1;
                    let (creating, was_locked) = (!state.exists, state.locked);
                    drop(state);
                    client.write_all(&encode_method_reply(1, None, call.serial, &[])).unwrap();
                    let Ok(typed) = answers.lock().unwrap().recv() else { return };
                    let mut state = store.lock().unwrap();
                    // Like GNOME Keyring: no answer once another program has made or unlocked the store.
                    let (from, iface, signal) = if creating && state.exists {
                        ("/service", "org.freedesktop.Secret.Service", "CollectionCreated")
                    } else if !creating && was_locked && !state.locked && unsaved.is_none() {
                        ("/service", "org.freedesktop.Secret.Service", "CollectionChanged")
                    } else {
                        ("/prompt", "org.freedesktop.Secret.Prompt", "Completed")
                    };
                    (state.exists, state.locked) = (state.exists || typed, was_locked && !typed);
                    if typed && (!was_locked || unsaved.is_some()) {
                        access = Some(state.restarts);
                    }
                    if typed && unsaved.is_some() {
                        state.secret = unsaved.take();
                    }
                    drop(state);
                    let result = [Value::Bool(!typed), Value::Variant(Box::new(path("/")))];
                    let _ = client.write_all(&encode_signal(2, from, iface, signal, &result));
                    continue;
                }
                "Get" if call.body[1] == Value::String("Collections".into()) => {
                    let all = state.exists.then(|| path("/login")).into_iter().collect();
                    vec![Value::Variant(Box::new(Value::Array("o".into(), all)))]
                }
                "Get" => vec![Value::Variant(Box::new(Value::Bool(state.locked)))],
                "CreateItem" if state.keepassxc => {
                    unsaved = Some(call.body[1].clone());
                    vec![path("/"), path("/prompt")]
                }
                _ if state.locked || !state.exists => {
                    let name = if state.exists {
                        "org.freedesktop.Secret.Error.IsLocked"
                    } else {
                        "org.freedesktop.DBus.Error.UnknownMethod"
                    };
                    client.write_all(&encode_error_reply(1, None, call.serial, name, "no")).unwrap();
                    continue;
                }
                "GetSecret" => vec![state.secret.clone().unwrap()],
                "CreateItem" => {
                    state.secret = Some(call.body[1].clone());
                    vec![path("/item"), path("/")]
                }
                "Delete" => {
                    state.secret = None;
                    vec![path("/")]
                }
                other => panic!("unexpected {other}"),
            };
            client.write_all(&encode_method_reply(1, None, call.serial, &body)).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_password_store_is_made_and_unlocked_through_its_own_dialog() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("automater-keyring-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bus = std::os::unix::net::UnixListener::bind(dir.join("bus")).unwrap();
        // The only test in this crate that opens the session bus.
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", dir.display()));
        std::env::set_var("XDG_CURRENT_DESKTOP", "KDE");
        let store =
            FakeStore { exists: false, locked: false, secret: None, dialogs: 0, keepassxc: false, restarts: 0 };
        let store = Arc::new(Mutex::new(store));
        let (person, answers) = std::sync::mpsc::channel();
        let (served, answers) = (Arc::clone(&store), Arc::new(Mutex::new(answers)));
        std::thread::spawn(move || {
            for client in bus.incoming() {
                let (store, answers) = (Arc::clone(&served), Arc::clone(&answers));
                std::thread::spawn(move || serve_fake_store(client.unwrap(), store, answers));
            }
        });
        let entry = Entry::new("ai.automater.test", "alice").unwrap();
        let read = || entry.get_password();
        let ok = |secret: &str| Ok(secret.to_string());
        let lock = || store.lock().unwrap().locked = true;
        let dialogs = || std::mem::take(&mut store.lock().unwrap().dialogs);
        let locked = || Err(Error::Locked);

        // No store yet: only a save asks for one, and once refused only after the person signs in.
        let save = || entry.set_password("first");
        person.send(false).unwrap();
        assert_eq!((read(), save(), save()), (Err(Error::NoEntry), Err(Error::NoStore), Err(Error::NoStore)));
        assert_eq!((read(), dialogs()), (Err(Error::NoEntry), 1));
        ask_to_unlock_again();
        for made_by_another in [true, false] {
            (store.lock().unwrap().exists, store.lock().unwrap().secret) = (false, None);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| assert_eq!(save(), Ok(())));
                }
                std::thread::sleep(Duration::from_millis(100));
                store.lock().unwrap().exists = made_by_another;
                person.send(true).unwrap();
            });
            assert_eq!((read(), dialogs()), (ok("first"), 1));
        }

        // Unlocked: no dialog.
        entry.set_password("first").unwrap();
        assert_eq!((read(), dialogs()), (ok("first"), 0));

        // Several readers wait for the answer to one dialog.
        for unlocked_by_another in [true, false] {
            lock();
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| assert_eq!(read(), ok("first")));
                }
                std::thread::sleep(Duration::from_millis(100));
                store.lock().unwrap().locked = !unlocked_by_another;
                person.send(true).unwrap();
            });
            assert_eq!(dialogs(), 1);
        }

        // Once closed, reads and saves stay quiet until the person starts something.
        lock();
        let save = || entry.set_password("second");
        for _ in 0..2 {
            ask_to_unlock_again();
            person.send(false).unwrap();
            assert_eq!((read(), save(), read()), (locked(), Err(Error::Locked), locked()));
            assert_eq!(dialogs(), 1);
        }
        ask_to_unlock_again();
        person.send(true).unwrap();
        assert_eq!((save(), dialogs()), (Ok(()), 1));
        assert_eq!((read(), dialogs()), (ok("second"), 0));

        // Nobody answers: callers give up, later ones at once, and nothing is written afterwards.
        lock();
        assert_eq!(entry.set_password("third"), Err(Error::Locked));
        let start = Instant::now();
        assert_eq!((read(), entry.set_password("fourth")), (locked(), Err(Error::Locked)));
        assert!(start.elapsed() < Duration::from_millis(250));
        person.send(true).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((read(), dialogs()), (ok("second"), 1));

        // Someone who signs in gets longer than a background read does.
        for exists in [true, false] {
            (store.lock().unwrap().exists, store.lock().unwrap().locked) = (exists, exists);
            std::thread::scope(|scope| {
                let sign_in = scope.spawn(open_for_sign_in);
                std::thread::sleep(Duration::from_millis(100));
                if exists {
                    assert_eq!(read(), locked());
                }
                std::thread::sleep(Duration::from_millis(800));
                assert!(!sign_in.is_finished());
                person.send(true).unwrap();
            });
            assert_eq!((read(), dialogs()), (ok("second"), 1));
        }

        // KeePassXC: an unlocked store still asks, so a renewed sign-in is not lost.
        lock();
        store.lock().unwrap().keepassxc = true;
        person.send(false).unwrap();
        assert_eq!((save(), save(), dialogs()), (Err(Error::Locked), Err(Error::Locked), 1));
        store.lock().unwrap().locked = false;
        person.send(true).unwrap();
        assert_eq!((save(), read(), dialogs()), (Ok(()), ok("second"), 1));

        // KeePassXC: allowed once, every read is, and once closed it stays closed.
        store.lock().unwrap().restarts += 1;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert_eq!(read(), ok("second")));
            }
            person.send(true).unwrap();
        });
        assert_eq!((read(), dialogs()), (ok("second"), 1));
        lock();
        ask_to_unlock_again();
        person.send(false).unwrap();
        assert_eq!((read(), read(), dialogs()), (locked(), locked(), 1));
        // KeePassXC without a shared database has nothing to find.
        store.lock().unwrap().exists = false;
        assert_eq!((read(), dialogs()), (Err(Error::NoEntry), 0));
        store.lock().unwrap().exists = true;

        // Removing something always asks.
        lock();
        ask_to_unlock_again();
        person.send(false).unwrap();
        person.send(true).unwrap();
        assert_eq!((read(), entry.delete_credential(), dialogs()), (locked(), Ok(()), 2));
        assert_eq!(read(), Err(Error::NoEntry));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
