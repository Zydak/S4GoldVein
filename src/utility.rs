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

pub fn write_text_section(address: usize, bytes: &[u8]) -> bool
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
pub const GFX_BASE_ADDRESS_IDA: usize = 0x18C00000;

// RVAs
// GfxRenderBackend struct field offsets
pub const GFX_RENDER_BACKEND_PTR: usize = 0x18C664F4 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_BACKEND_D3D_LANDSCAPE_DEVICE_OFFSET: usize = 0x14;
pub const GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET: u8 = 0x38;
pub const GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET: u8 = 0x3C;
pub const GFX_RENDER_BACKEND_HW_INIT_DONE_OFFSET: usize = 0x6F5;

pub const GFX_MODE_3_WIDTH_IMMEDIATE: usize = 0x18C1069A - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_3_HEIGHT_IMMEDIATE: usize = 0x18C1069F - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_SURFACE_SLOT5_HEIGHT_CLASS2: usize = 0x18C33510 - GFX_BASE_ADDRESS_IDA;
pub const GFX_ACTIVE_RENDER_CONFIG: usize = 0x18C38FC8 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAM_WINDOW_SCREEN_X: usize = 0x18C39040 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAM_WINDOW_SCREEN_Y: usize = 0x18C39044 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAM_WINDOW_WIDTH: usize = 0x18C39048 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAM_WINDOW_HEIGHT: usize = 0x18C3904C - GFX_BASE_ADDRESS_IDA;
pub const GFX_SET_HARDWARE_VIEWPORT_RECTANGLES_FN: usize = 0x18C0E910 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_LANDSCAPE_FN: usize = 0x18C2C240 - GFX_BASE_ADDRESS_IDA;

pub const GFX_RENDER_CAMERA_WINDOW_IS_LOST_SURFACE_IMMEDIATE: usize = 0x18C2C2E4 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_BLIT_SURFACE_IMMEDIATE: usize = 0x18C2C5E7 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_LOCK_SURFACE_IMMEDIATE: usize = 0x18C2C672 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_UNLOCK_SURFACE_IMMEDIATE: usize = 0x18C2E795 - GFX_BASE_ADDRESS_IDA;

pub const GFX_RENDER_CAMERA_WINDOW_BLIT_INSTRUCTION: usize = 0x18C05940 - GFX_BASE_ADDRESS_IDA;

// COM / wrapper vtable offsets
pub const GFX_SURFACE_WRAPPER_GET_RAW_SURFACE_VTBL_OFFSET: usize = 0x44;
pub const ID3DDEVICE7_SET_RENDER_TARGET_VTBL_OFFSET: usize = 0x20;

//
// --------------------------------------------- S4_Main.exe ---------------------------------------------
pub const S4_MAIN_ADDRESS_IDA: usize = 0x00400000;

// RVAs
pub const S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY: usize = 0x00665B58 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY: usize = 0x00665B5C - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_VIEWPORT_LEFT_EDGE_ARG: usize = 0x004CA9F9 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_CGFXMANAGER_GET_GUI_IMAGE_FN: usize = 0x00585E30 - S4_MAIN_ADDRESS_IDA;

//
// --------------------------------------------- GuiEngine2.dll ---------------------------------------------
pub const GUI_BASE_ADDRESS_IDA: usize = 0x18800000;

// RVAs
pub const GUI_OPEN_DIALOG_FUNCTION: usize = 0x188039F0 - GUI_BASE_ADDRESS_IDA;
pub const GUI_SET_BUFFER_PTR: usize = 0x18811B08 - GUI_BASE_ADDRESS_IDA;
pub const GUI_REDRAW_DIALOG_SIZE_GUARD_INSTRUCTION: usize = 0x18803DB7 - GUI_BASE_ADDRESS_IDA;
pub const GUI_SET_WIDTH_OF_LEFT_GUI_BORDER_ARG: usize = 0x1880776C - GUI_BASE_ADDRESS_IDA;