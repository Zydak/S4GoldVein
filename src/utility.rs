use ilhook::x86::{
    CallbackOption, HookFlags, HookPoint, HookType, Hooker, JmpToRetRoutine, RetnRoutine,
};
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering},
};

pub type BOOL = i32;
pub type DWORD = u32;
pub type LPVOID = *mut c_void;
pub type LPCSTR = *const u8;
pub type HANDLE = *mut c_void;
pub type HINSTANCE = *mut c_void;

pub const DLL_PROCESS_ATTACH: DWORD = 1;
pub const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

#[link(name = "kernel32")]
unsafe extern "system" {
    pub unsafe fn GetModuleHandleA(lpModuleName: LPCSTR) -> HINSTANCE;
    pub unsafe fn GetModuleFileNameA(
        hModule: HINSTANCE,
        lpFilename: *mut u8,
        nSize: DWORD,
    ) -> DWORD;
    pub unsafe fn VirtualProtect(
        lpAddress: LPVOID,
        dwSize: usize,
        flNewProtect: DWORD,
        lpflOldProtect: *mut DWORD,
    ) -> BOOL;
    pub unsafe fn FlushInstructionCache(
        hProcess: HANDLE,
        lpBaseAddress: *const c_void,
        dwSize: usize,
    ) -> BOOL;
    pub unsafe fn GetCurrentProcess() -> HANDLE;
    pub unsafe fn AllocConsole() -> BOOL;
    pub unsafe fn TerminateProcess(hProcess: HANDLE, uExitCode: DWORD) -> BOOL;
}

pub fn require_module(
    module_name_cstr: &[u8],
    display_name: &str,
) -> Result<usize, Box<dyn std::error::Error>> {
    let base = unsafe { GetModuleHandleA(module_name_cstr.as_ptr()) } as usize;
    if base == 0 {
        return Err(format!(
            "Failed to find loaded module '{}': {}",
            display_name,
            std::io::Error::last_os_error()
        )
        .into());
    }
    return Ok(base);
}

pub fn get_module_path(handle: HINSTANCE) -> Option<String> {
    if handle.is_null() {
        return None;
    }
    let mut buf = [0u8; 512];
    let len = unsafe { GetModuleFileNameA(handle, buf.as_mut_ptr(), buf.len() as DWORD) } as usize;
    if len == 0 {
        return None;
    }
    return Some(String::from_utf8_lossy(&buf[..len.min(buf.len())]).into_owned());
}

#[link(name = "user32")]
unsafe extern "system" {
    pub unsafe fn _MessageBoxA(
        hWnd: *mut c_void,
        lpText: LPCSTR,
        lpCaption: LPCSTR,
        uType: u32,
    ) -> i32;
}

pub fn write_text_section(
    address: usize,
    bytes: &[u8],
    original_bytes: Option<&[u8]>,
) -> Result<(), Box<dyn std::error::Error>> {
    let address = address as *mut u8;
    unsafe {
        if let Some(original_bytes) = original_bytes {
            if bytes.len() != original_bytes.len() {
                return Err(format!(
                    "write_text_section incorrect length at address {:#X}! {} vs {}",
                    address.addr(),
                    bytes.len(),
                    original_bytes.len()
                )
                .into());
            }

            let actual_bytes = std::slice::from_raw_parts(address, original_bytes.len());
            if actual_bytes != original_bytes {
                return Err(format!(
                    "Critical error! write_text_section bytes mismatch at {:#X}. Expected: {:?}, actual: {:?}. Please make sure you're running the Gold version from GOG (v2.50.1516 build 10141202). This is the only compatible version for now.",
                    address.addr(),
                    original_bytes,
                    actual_bytes).into()
                );
            }
        }
        let mut old: u32 = 0;
        if VirtualProtect(
            address.cast(),
            bytes.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err(format!(
                "Failed to change permission of a memory page. Address: {:#X}, bytes: {:?}, OS error: {}",
                address.addr(),
                bytes,
                std::io::Error::last_os_error()
            )
            .into());
        }

        std::ptr::copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
        if FlushInstructionCache(GetCurrentProcess(), address.cast(), bytes.len()) == 0 {
            return Err(format!(
                "Failed to flush instruction cache. Address: {:#X}, bytes: {:?}, OS error: {}",
                address.addr(),
                bytes,
                std::io::Error::last_os_error()
            )
            .into());
        }
        let mut ignored = 0;
        if VirtualProtect(address.cast(), bytes.len(), old, &mut ignored) == 0 {
            return Err(format!(
                "Failed to restore memory page permissions. Address: {:#X}, bytes: {:?}, OS error: {}",
                address.addr(),
                bytes,
                std::io::Error::last_os_error()
            )
            .into());
        }
        return Ok(());
    }
}

// Walks a loaded Portable Executable module's section headers in memory and returns its .text code section slice.
// Used by the Software shadow detour scanner to find every inlined run-length encoded shadow loop in GfxEngine.dll.
pub fn find_text_section(module_base: usize) -> Option<&'static [u8]> {
    if module_base == 0 {
        return None;
    }

    unsafe {
        // Check the "MZ" header signature; if it is missing, this is not a valid module header.
        let mz_signature = *(module_base as *const u16);
        if mz_signature != 0x5A4D {
            return None;
        }

        // Read the offset to the Portable Executable headers from offset 0x3C.
        let portable_executable_header_offset = *((module_base + 0x3C) as *const i32) as usize;

        // Check the PE header signature that should equal "PE\0\0".
        let portable_executable_headers = module_base + portable_executable_header_offset;
        if *(portable_executable_headers as *const u32) != 0x00004550 {
            return None;
        }

        let number_of_sections = *((portable_executable_headers + 6) as *const u16) as usize;
        let optional_header_size = *((portable_executable_headers + 20) as *const u16) as usize;
        let first_section_header = portable_executable_headers + 24 + optional_header_size;

        // Each IMAGE_SECTION_HEADER is 40 bytes: 8-byte name, VirtualSize at +8, VirtualAddress at +12.
        for section_index in 0..number_of_sections {
            let section_header = first_section_header + section_index * 40;
            let name = std::slice::from_raw_parts(section_header as *const u8, 8);
            if name == b".text\0\0\0" {
                let virtual_size = *((section_header + 8) as *const u32) as usize;
                let virtual_address = *((section_header + 12) as *const u32) as usize;
                return Some(std::slice::from_raw_parts(
                    (module_base + virtual_address) as *const u8,
                    virtual_size,
                ));
            }
        }
    }

    return None;
}

pub fn install_jump_to_return_hook(
    hook_address: usize,
    resume_address: usize,
    callback: JmpToRetRoutine,
    hooks: &mut Vec<usize>,
) -> Result<(), Box<dyn std::error::Error>> {
    let hook = unsafe {
        Hooker::new(
            hook_address,
            HookType::JmpToRet(callback),
            CallbackOption::None,
            resume_address,
            HookFlags::empty(),
        )
        .hook()
        .map_err(|error| format!("Failed to install JmpToRet hook at {hook_address:#X} (resume={resume_address:#X}): {error}"))?
    };
    hooks.push(Box::into_raw(Box::new(hook)) as usize);

    return Ok(());
}

#[inline]
pub fn virtual_table_method(object: *mut c_void, virtual_table_offset: usize) -> usize {
    let virtual_table = unsafe { *(object as *const *const usize) };
    return unsafe { *virtual_table.byte_add(virtual_table_offset) };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GuiRectangle {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub const DDERR_SURFACELOST: i32 = -2005532222;
// Thin wrappers around Settlers 4's internal Gfx_Surface virtual table methods (see Gfx_SurfaceA virtual table in GfxEngine.dll)
#[inline]
pub fn gfx_surface_lock(
    surface_wrapper: *mut c_void,
    pitch_out: &mut u32,
    pixels_out: &mut *mut u16,
) -> i32 {
    type LockFunction =
        unsafe extern "thiscall" fn(*mut c_void, *mut u32, *mut *mut u16, i32) -> i32;
    let method_address = virtual_table_method(
        surface_wrapper,
        GFX_SURFACE_WRAPPER_LOCK_VIRTUAL_TABLE_OFFSET,
    );
    let lock_function: LockFunction = unsafe { std::mem::transmute(method_address) };

    return unsafe {
        lock_function(
            surface_wrapper,
            pitch_out as *mut u32,
            pixels_out as *mut *mut u16,
            1,
        )
    };
}

#[inline]
pub fn gfx_surface_unlock(surface_wrapper: *mut c_void) {
    type UnlockFunction = unsafe extern "thiscall" fn(*mut c_void);
    let method_address = virtual_table_method(
        surface_wrapper,
        GFX_SURFACE_WRAPPER_UNLOCK_VIRTUAL_TABLE_OFFSET,
    );
    let unlock_function: UnlockFunction = unsafe { std::mem::transmute(method_address) };

    unsafe { unlock_function(surface_wrapper) };
}

#[inline]
pub fn gfx_surface_restore(surface_wrapper: *mut c_void) -> i32 {
    type RestoreFunction = unsafe extern "thiscall" fn(*mut c_void) -> i32;
    let method_address = virtual_table_method(
        surface_wrapper,
        GFX_SURFACE_WRAPPER_RESTORE_VIRTUAL_TABLE_OFFSET,
    );
    let unlock_function: RestoreFunction = unsafe { std::mem::transmute(method_address) };

    return unsafe { unlock_function(surface_wrapper) };
}

#[inline]
pub fn gfx_surface_set_color_key(
    surface_wrapper: *mut c_void,
    color_key_pointer: *const c_void,
) -> i32 {
    type SetColorKeyFunction = unsafe extern "thiscall" fn(*mut c_void, i32, *const c_void) -> i32;
    let method_address = virtual_table_method(
        surface_wrapper,
        GFX_SURFACE_WRAPPER_SET_COLOR_KEY_VIRTUAL_TABLE_OFFSET,
    );
    let set_color_key_function: SetColorKeyFunction =
        unsafe { std::mem::transmute(method_address) };

    // 8 == DDCKEY_SRCBLT
    return unsafe { set_color_key_function(surface_wrapper, 8, color_key_pointer) };
}

#[inline]
pub fn gfx_surface_blit(
    destination_surface: *mut c_void,
    destination_rectangle: *const GuiRectangle,
    source_surface: *mut c_void,
    source_rectangle: *const GuiRectangle,
    flags: u32,
) -> i32 {
    type BlitFunction = unsafe extern "thiscall" fn(
        *mut c_void,
        *const GuiRectangle,
        *mut c_void,
        *const GuiRectangle,
        u32,
        *mut c_void,
    ) -> i32;
    let method_address = virtual_table_method(
        destination_surface,
        GFX_SURFACE_WRAPPER_BLIT_VIRTUAL_TABLE_OFFSET,
    );
    let blit_function: BlitFunction = unsafe { std::mem::transmute(method_address) };

    return unsafe {
        blit_function(
            destination_surface,
            destination_rectangle,
            source_surface,
            source_rectangle,
            flags,
            null_mut(),
        )
    };
}

#[inline]
pub fn get_raw_directdraw7_surface(surface_wrapper: *mut c_void) -> *mut c_void {
    // Every Gfx_Surface wrapper has a virtual method at virtual table + 0x44.
    // Find that method and use it to retrieve the raw IDirectDrawSurface7* Component Object Model pointer.
    type GetRawSurfaceFunction = unsafe extern "thiscall" fn(*mut c_void) -> *mut c_void;

    let virtual_table = unsafe { *(surface_wrapper as *const *const usize) };
    let method_address = unsafe {
        *virtual_table.byte_add(GFX_SURFACE_WRAPPER_GET_RAW_SURFACE_VIRTUAL_TABLE_OFFSET)
    };
    let get_raw_surface: GetRawSurfaceFunction = unsafe { std::mem::transmute(method_address) };

    unsafe { get_raw_surface(surface_wrapper) }
}

#[inline]
pub fn direct3d7_set_render_target(
    direct3d_device: *mut c_void,
    raw_directdraw_surface: *mut c_void,
) -> i32 {
    type SetRenderTargetFunction = unsafe extern "stdcall" fn(*mut c_void, *mut c_void, u32) -> i32;

    // SetRenderTarget is at virtual table + 0x20 inside the IDirect3DDevice7 Component Object Model interface
    let virtual_table = unsafe { *(direct3d_device as *const *const usize) };
    let method_address =
        unsafe { *virtual_table.byte_add(DIRECT3D_DEVICE7_SET_RENDER_TARGET_VIRTUAL_TABLE_OFFSET) };
    let set_render_target: SetRenderTargetFunction = unsafe { std::mem::transmute(method_address) };

    unsafe { set_render_target(direct3d_device, raw_directdraw_surface, 0) }
}

pub fn install_return_hook(
    address: usize,
    callback: RetnRoutine,
    user_data: usize,
    storage: &AtomicPtr<HookPoint>,
) -> Result<(), Box<dyn std::error::Error>> {
    return install_return_hook_with_stack_cleanup(address, 0, callback, user_data, storage);
}

pub fn install_return_hook_with_stack_cleanup(
    address: usize,
    stack_cleanup_bytes: usize,
    callback: RetnRoutine,
    user_data: usize,
    storage: &AtomicPtr<HookPoint>,
) -> Result<(), Box<dyn std::error::Error>> {
    let hook_point = unsafe {
        Hooker::new(
            address,
            HookType::Retn(stack_cleanup_bytes, callback),
            CallbackOption::None,
            user_data,
            HookFlags::empty(),
        )
        .hook()
        .map_err(|error| {
            format!("Failed to install Retn({stack_cleanup_bytes}) hook at {address:#X}: {error}")
        })?
    };

    let old = storage.swap(Box::into_raw(Box::new(hook_point)), Ordering::SeqCst);
    if !old.is_null() {
        unsafe { drop(Box::from_raw(old)) };
    }

    return Ok(());
}

pub const CAMPAIGN_COUNT: usize = 15;
pub const CAMPAIGN_MAX_MISSIONS: [u8; CAMPAIGN_COUNT] =
    [3, 3, 3, 12, 5, 5, 5, 3, 3, 1, 4, 4, 4, 4, 12];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(usize)]
pub enum WindowMode {
    #[default]
    Auto = 0,
    Windowed = 1,
    Borderless = 2,
}

#[derive(Default, Debug)]
pub struct LauncherSettings {
    pub resolution_width: u32,
    pub resolution_height: u32,
    pub window_mode: WindowMode,
    pub dx11_presenter: bool,
    pub in_game_resolution: bool,
    pub center_zoom: bool,
    pub skip_intro_trailers: bool,
    pub transparent_shadows: bool,
    pub transparent_ui: bool,
    pub unlock_campaigns: bool,
    pub campaign_unlock_counts: [u8; CAMPAIGN_COUNT],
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

// Relative Virtual Addresses
// GfxRenderBackend struct field offsets
pub const GFX_RENDER_BACKEND_POINTER: usize = 0x18C664F4 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_BACKEND_DIRECT3D_LANDSCAPE_DEVICE_OFFSET: usize = 0x14;
pub const GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET: u8 = 0x38;
pub const GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET: u8 = 0x3C;
pub const GFX_RENDER_BACKEND_GUI_SURFACES_OFFSET: usize = 0x110;
pub const GFX_RENDER_BACKEND_HARDWARE_INITIALIZATION_DONE_OFFSET: usize = 0x6F5;
pub const GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET: usize = 0x718;
pub const GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET: usize = 0x71B;

pub const GFX_MODE_0_WIDTH_IMMEDIATE: usize = 0x18C10676 - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_0_HEIGHT_IMMEDIATE: usize = 0x18C1067B - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_1_WIDTH_IMMEDIATE: usize = 0x18C10682 - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_1_HEIGHT_IMMEDIATE: usize = 0x18C10687 - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_2_WIDTH_IMMEDIATE: usize = 0x18C1068E - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_2_HEIGHT_IMMEDIATE: usize = 0x18C10693 - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_3_WIDTH_IMMEDIATE: usize = 0x18C1069A - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_3_HEIGHT_IMMEDIATE: usize = 0x18C1069F - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_4_WIDTH_IMMEDIATE: usize = 0x18C106A6 - GFX_BASE_ADDRESS_IDA;
pub const GFX_MODE_4_HEIGHT_IMMEDIATE: usize = 0x18C106AB - GFX_BASE_ADDRESS_IDA;
pub const GFX_ACTIVE_RENDER_CONFIGURATION: usize = 0x18C38FC8 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAMERA_WINDOW_SCREEN_X: usize = 0x18C39040 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAMERA_WINDOW_SCREEN_Y: usize = 0x18C39044 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAMERA_WINDOW_WIDTH: usize = 0x18C39048 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CAMERA_WINDOW_HEIGHT: usize = 0x18C3904C - GFX_BASE_ADDRESS_IDA;
pub const GFX_SET_HARDWARE_VIEWPORT_RECTANGLES_FUNCTION: usize = 0x18C0E910 - GFX_BASE_ADDRESS_IDA;
pub const GFX_COMPOSITE_VISIBLE_GUI_SURFACES_FUNCTION: usize = 0x18C08560 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_LANDSCAPE_FUNCTION: usize = 0x18C2C240 - GFX_BASE_ADDRESS_IDA;
pub const GFX_NORMALIZE_AND_LOG_RENDER_CONFIGURATION_FUNCTION: usize =
    0x18C10520 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SHOW_FRAME_FUNCTION: usize = 0x18C0F850 - GFX_BASE_ADDRESS_IDA;
pub const GFX_IS_RESOLUTION_POSSIBLE_FUNCTION: usize = 0x18C0FC90 - GFX_BASE_ADDRESS_IDA;

// Direct3D 11 display wrapper patches inside GfxEngine.dll (keeps surfaces offscreen in 16-bit without changing desktop mode)
pub const GFX_PROBE_HARDWARE_CAPABILITIES_FULLSCREEN_LOAD: usize =
    0x18C01212 - GFX_BASE_ADDRESS_IDA;
pub const GFX_PROBE_SOFTWARE_CAPABILITIES_FULLSCREEN_LOAD: usize =
    0x18C019BF - GFX_BASE_ADDRESS_IDA;
pub const GFX_SURFACE_A_CREATE_MEMORY_POOL_IMMEDIATE: usize = 0x18C04587 - GFX_BASE_ADDRESS_IDA;
pub const GFX_INITIALIZE_SOFTWARE_COOPERATIVE_LEVEL_IMMEDIATE: usize =
    0x18C0D579 - GFX_BASE_ADDRESS_IDA;
pub const GFX_INITIALIZE_SOFTWARE_SKIP_SET_DISPLAY_MODE_JUMP: usize =
    0x18C0D5B8 - GFX_BASE_ADDRESS_IDA;
pub const GFX_INITIALIZE_SOFTWARE_SKIP_CLEAR_PRIMARY_JUMP: usize =
    0x18C0D6DE - GFX_BASE_ADDRESS_IDA;
pub const GFX_INITIALIZE_SOFTWARE_SKIP_16BIT_CHECK_JUMP: usize = 0x18C0D718 - GFX_BASE_ADDRESS_IDA;
pub const GFX_DESTROY_BACKEND_SKIP_RESTORE_DISPLAY_MODE_JUMP: usize =
    0x18C0F424 - GFX_BASE_ADDRESS_IDA;
pub const GFX_CONFIGURED_WINDOW_HANDLE: usize = 0x18C38FD4 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SUPPRESS_SHOW_FRAME_FLAG: usize = 0x18C40A5C - GFX_BASE_ADDRESS_IDA;
pub const GFX_IMPORT_SCREEN_TO_CLIENT_POINTER: usize = 0x18C3108C - GFX_BASE_ADDRESS_IDA;

pub const GFX_RENDER_CAMERA_WINDOW_IS_LOST_SURFACE_IMMEDIATE: usize =
    0x18C2C2E4 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_BLIT_SURFACE_IMMEDIATE: usize =
    0x18C2C5E7 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_LOCK_SURFACE_IMMEDIATE: usize =
    0x18C2C672 - GFX_BASE_ADDRESS_IDA;
pub const GFX_RENDER_CAMERA_WINDOW_UNLOCK_SURFACE_IMMEDIATE: usize =
    0x18C2E795 - GFX_BASE_ADDRESS_IDA;

pub const GFX_RENDER_CAMERA_WINDOW_BLIT_INSTRUCTION: usize = 0x18C05940 - GFX_BASE_ADDRESS_IDA;

// Software run-length encoded shadow renderer state
pub const GFX_PIXEL_FORMAT_MODE: usize = 0x18C39024 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SHADOW_ROW_Y: usize = 0x18CB7E14 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SHADOW_ZOOM_STEP: usize = 0x18CB7E24 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SHADOW_CLIP_LEFT: usize = 0x18CB7E44 - GFX_BASE_ADDRESS_IDA;
pub const GFX_SHADOW_CLIP_RIGHT: usize = 0x18CB7E48 - GFX_BASE_ADDRESS_IDA;

// GUI surface compositing state
pub const GFX_GUI_SURFACE_SLOT_COUNT: usize = 14;
pub const GFX_OUTPUT_WIDTH: usize = 0x18C38FD8 - GFX_BASE_ADDRESS_IDA;
pub const GFX_OUTPUT_HEIGHT: usize = 0x18C38FDC - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_SOURCE_COLOR_KEY_BLUE: usize = 0x18C38FC0 - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_SURFACE_DESCRIPTIONS: usize = 0x18C40A68 - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_CLIPPED_DESTINATION_RECTANGLES: usize = 0x18C40B88 - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_SURFACE_VISIBLE_FLAGS: usize = 0x18C40D50 - GFX_BASE_ADDRESS_IDA;
pub const GFX_GUI_CLIPPED_SOURCE_RECTANGLES: usize = 0x18C40D60 - GFX_BASE_ADDRESS_IDA;

// Component Object Model / surface wrapper virtual table offsets
pub const GFX_SURFACE_WRAPPER_RESTORE_VIRTUAL_TABLE_OFFSET: usize = 0x04;
pub const GFX_SURFACE_WRAPPER_BLIT_VIRTUAL_TABLE_OFFSET: usize = 0x14;
pub const GFX_SURFACE_WRAPPER_LOCK_VIRTUAL_TABLE_OFFSET: usize = 0x1C;
pub const GFX_SURFACE_WRAPPER_UNLOCK_VIRTUAL_TABLE_OFFSET: usize = 0x20;
pub const GFX_SURFACE_WRAPPER_SET_COLOR_KEY_VIRTUAL_TABLE_OFFSET: usize = 0x30;
pub const GFX_SURFACE_WRAPPER_GET_RAW_SURFACE_VIRTUAL_TABLE_OFFSET: usize = 0x44;
pub const DIRECT3D_DEVICE7_SET_RENDER_TARGET_VIRTUAL_TABLE_OFFSET: usize = 0x20;

//
// --------------------------------------------- S4_Main.exe ---------------------------------------------
pub const S4_MAIN_ADDRESS_IDA: usize = 0x00400000;

// Relative Virtual Addresses
pub const S4_MAIN_MODE_0_WIDTH_TABLE_ENTRY: usize = 0x00665B40 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_0_HEIGHT_TABLE_ENTRY: usize = 0x00665B44 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_1_WIDTH_TABLE_ENTRY: usize = 0x00665B48 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_1_HEIGHT_TABLE_ENTRY: usize = 0x00665B4C - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_2_WIDTH_TABLE_ENTRY: usize = 0x00665B50 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_2_HEIGHT_TABLE_ENTRY: usize = 0x00665B54 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY: usize = 0x00665B58 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY: usize = 0x00665B5C - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_4_WIDTH_TABLE_ENTRY: usize = 0x00665B60 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_MODE_4_HEIGHT_TABLE_ENTRY: usize = 0x00665B64 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_RESOLUTION_TABLE: usize = 0x00665B40 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_RENDER_CONFIG_HEADER: usize = 0x007B9398 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_RENDER_CONFIG_RESOLUTION_MODE: usize = 0x007B93A0 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_VIEWPORT_LEFT_EDGE_ARGUMENT: usize = 0x004CA9F9 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_APPLY_RENDER_WINDOW_STYLE_AND_SIZE_FUNCTION: usize =
    0x004ED2B0 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_EVENT22_SKIP_MINIMIZE_JUMP: usize = 0x004EA706 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_WINDOW_HANDLE: usize = 0x00A326AC - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_IMPORT_SCREEN_TO_CLIENT_POINTER: usize = 0x005C1890 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_IMPORT_GET_WINDOW_RECT_POINTER: usize = 0x005C18A0 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_IMPORT_CLIENT_TO_SCREEN_POINTER: usize = 0x005C18A4 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_IMPORT_CREATE_WINDOW_EX_A_POINTER: usize = 0x005C18AC - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_STARTUP_INTRO_TRAILERS_GATE_JUMP: usize = 0x004EB2CE - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_ZOOM_COORDINATES_INSTRUCTION: usize = 0x004CA92C - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_DEFAULT_SCREEN_MODE_PUSH_IMMEDIATE: usize = 0x004E74F1 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_INIT_RENDER_ENV_SCREEN_MODE_LOAD: usize = 0x004EC2BE - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_GUI_LAYOUT_RESOURCES_MIN_HEIGHT_IMMEDIATE: usize =
    0x00561568 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_GUI_LAYOUT_CAMERA_WINDOW_MIN_HEIGHT_IMMEDIATE: usize =
    0x00561621 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_CAMPAIGN_GET_PROGRESS_FUNCTION: usize = 0x004E9470 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_CAMPAIGN_MATCH_FINISHED_CALL_RETURN: usize = 0x004C5D1B - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_CAMPAIGN_SET_PROGRESS_CALL_RETURN: usize = 0x004E9650 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_GAME_SPEED: usize = 0x00652250 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_GAME_SETTINGS_POINTER: usize = 0x007B65C0 - S4_MAIN_ADDRESS_IDA;
pub const S4_MAIN_GAME_STATE_HANDLE_EVENT_FUNCTION: usize = 0x004C75F0 - S4_MAIN_ADDRESS_IDA;

//
// --------------------------------------------- GuiEngine2.dll ---------------------------------------------
pub const GUI_BASE_ADDRESS_IDA: usize = 0x18800000;

// Relative Virtual Addresses
pub const GUI_FILL_STIPPLE_RECTANGLE_16_FUNCTION: usize = 0x188023D0 - GUI_BASE_ADDRESS_IDA;
pub const GUI_FILL_CHECKER_RECTANGLE_16_FUNCTION: usize = 0x18802510 - GUI_BASE_ADDRESS_IDA;
pub const GUI_SET_WIDTH_OF_LEFT_GUI_BORDER_ARGUMENT: usize = 0x1880776C - GUI_BASE_ADDRESS_IDA;
