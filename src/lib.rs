#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
use std::{ptr::null_mut, sync::atomic::AtomicPtr};

use ilhook::{HookError, x86::{HookFlags, HookPoint, HookType, Hooker, Registers}};
use utility::*;

extern "cdecl" fn entry_point_hook(_regs: *mut Registers, _user_data: usize)
{
    unsafe
    {
        AllocConsole();
        println!("Hello from the dll!");
    
        MessageBoxA(null_mut(), b"Hello from dll\0".as_ptr(), b"The Settlers 4 Hook\0".as_ptr(), MB_OK | MB_ICONINFORMATION);
    
        ExitProcess(0);
    }
}

fn install_test_hook() -> Result<HookPoint, HookError>
{
    unsafe
    {
        Hooker::new(
            0x005B063A,
            HookType::JmpBack(entry_point_hook),
            ilhook::x86::CallbackOption::None,
            0,
            HookFlags::empty()
        )
        .hook()
    }
}

static TEST_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(_hinst_dll: HINSTANCE, fdw_reason: DWORD, _lpv_reserved: LPVOID) -> BOOL
{
    if fdw_reason == DLL_PROCESS_ATTACH
    {
        // match install_test_hook()
        // {
        //     Ok(hook) =>
        //     {
        //         TEST_HOOK.store(Box::into_raw(Box::new(hook)), std::sync::atomic::Ordering::Relaxed);
        //     }
        //     Err(_) => { return 0; }
        // }

        let width: u32 = 1920;
        let height: u32 = 1080;

        let width_bytes = width.to_le_bytes();
        let height_bytes = height.to_le_bytes();

        let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as u32;
        let gfx_base = unsafe { GetModuleHandleA(b"GfxEngine.dll\0".as_ptr()) } as u32;

        let width_success: bool = write_external_memory(gfx_base + GFX_MODE_3_WIDTH_IMMEDIATE, &width_bytes);
        let height_success: bool = write_external_memory(gfx_base + GFX_MODE_3_HEIGHT_IMMEDIATE, &height_bytes);

        let width1_success: bool = write_external_memory(main_base + S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY, &width_bytes);
        let height1_success: bool = write_external_memory(main_base + S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY, &height_bytes);

        return (width_success && height_success && width1_success && height1_success) as i32; // Windows API has inverted return code for whatever reason :p. 0 means error otherwise success, who tf designed this shit
    }

    return 1;
}