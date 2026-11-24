use std::ffi::c_void;

type BOOL = i32;
type DWORD = u32;
type LPVOID = *mut c_void;
type LPCSTR = *const u8;
type HANDLE = *mut c_void;
type HINSTANCE = *mut c_void;

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(_hinst_dll: HINSTANCE, fdw_reason: DWORD, _lpv_reserved: LPVOID) -> BOOL
{
    return 1;
}