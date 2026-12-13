//! Create with a protected DACL, not a later permissions change. This avoids
//! a race with inherited read permissions on a shared installation directory.
use std::fs::File;
use std::io;
use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

fn current_sid() -> io::Result<String> {
    // SAFETY: the aligned buffer holds TOKEN_USER plus the variable length SID.
    // The string returned by advapi32 is NUL terminated and freed by LocalFree.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut info = [0usize; 64];
        let mut size = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            &mut size,
        );
        let err = io::Error::last_os_error();
        CloseHandle(token);
        if result == 0 {
            return Err(err);
        }
        let sid = (*info.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(value)
    }
}

pub(super) fn create_private(path: &Path) -> io::Result<File> {
    let owner = current_sid()?;
    // A service runs as LocalSystem. Do not hand its control token to every
    // interactive login, even temporarily. An elevated administrator can use it.
    let admin = if owner == "S-1-5-18" {
        "(A;;FA;;;BA)"
    } else {
        ""
    };
    let dacl: Vec<u16> = format!("D:P(A;;FA;;;{owner}){admin}\0")
        .encode_utf16()
        .collect();
    let mut name = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    // SAFETY: UTF-16 buffers are terminated and live until CreateFileW returns.
    // The descriptor is copied by the OS, then released. A valid handle is
    // transferred exactly once to File and includes delete sharing for persist.
    unsafe {
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            dacl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            name.as_ptr(),
            FILE_GENERIC_WRITE | FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let err = io::Error::last_os_error();
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        Ok(File::from_raw_handle(handle))
    }
}
