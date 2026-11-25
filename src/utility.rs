#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

use std::ffi::c_void;

pub type BOOL = i32;
pub type DWORD = u32;
pub type LPVOID = *mut c_void;
pub type LPCSTR = *const u8;
pub type HANDLE = *mut c_void;
pub type HINSTANCE = *mut c_void;

pub const DLL_PROCESS_ATTACH: DWORD = 1;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;
pub const MB_OK: u32 = 0x00000000;
pub const MB_ICONINFORMATION: u32 = 0x00000040;

#[link(name = "kernel32")]
unsafe extern "system"
{
    pub unsafe fn GetModuleHandleA(lpModuleName: LPCSTR) -> HINSTANCE;
    pub unsafe fn VirtualProtect(lpAddress: LPVOID, dwSize: usize, flNewProtect: DWORD, lpflOldProtect: *mut DWORD) -> BOOL;
    pub unsafe fn FlushInstructionCache(hProcess: HANDLE, lpBaseAddress: *const c_void, dwSize: usize) -> BOOL;
    pub unsafe fn GetCurrentProcess() -> HANDLE;
    pub unsafe fn ExitProcess(uExitCode: u32) -> !;
    pub unsafe fn AllocConsole() -> BOOL;
}

#[link(name = "user32")]
unsafe extern "system"
{
    pub unsafe fn MessageBoxA(hWnd: *mut c_void, lpText: LPCSTR, lpCaption: LPCSTR, uType: u32) -> i32;
}

pub fn write_external_memory(address: u32, bytes: &[u8]) -> bool
{
    let address = address as *mut u8;
    unsafe
    {
        let mut old: u32 = 0;
        if VirtualProtect(address.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0
        {
            return false;
        }

        std::ptr::copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
        let flushed = FlushInstructionCache(GetCurrentProcess(), address.cast(), bytes.len()) != 0;
        let mut ignored = 0;
        let restored = VirtualProtect(address.cast(), bytes.len(), old, &mut ignored) != 0;
        return flushed && restored;
    }
}

// ------------------------------------------------------
//
// ADDRESS CONSTANTS
// All from IDA databases inside databases/ folder
//
// ------------------------------------------------------


//
// --------------------------------------------- GfxEngine.dll ---------------------------------------------
pub const GFX_BASE_ADDRESS_IDA: u32 = 0x18C00000;

// RVAs
pub const GFX_MODE_3_WIDTH_IMMEDIATE: u32 = 0x18C1069A - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_3_HEIGHT_IMMEDIATE: u32 = 0x18C1069F - GFX_BASE_ADDRESS_IDA;

//
// --------------------------------------------- S4_Main.exe ---------------------------------------------
pub const S4_MAIN_ADDRESS_IDA: u32 = 0x00400000;

// RVAs
pub const S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY: u32 = 0x00665B58 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY: u32 = 0x00665B5C - S4_MAIN_ADDRESS_IDA;