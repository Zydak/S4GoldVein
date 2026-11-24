use std::{ffi::{CString, c_void}, mem::zeroed, ptr::{null, null_mut}};

type BOOL = i32;
type DWORD = u32;
type HANDLE = *mut c_void;
type LPVOID = *mut c_void;
type LPCSTR = *const i8;

#[allow(non_snake_case)]
#[repr(C)]
struct STARTUPINFOA {
    cb: DWORD,
    lpReserved: *mut u8,
    lpDesktop: *mut u8,
    lpTitle: *mut u8,
    dwX: DWORD,
    dwY: DWORD,
    dwXSize: DWORD,
    dwYSize: DWORD,
    dwXCountChars: DWORD,
    dwYCountChars: DWORD,
    dwFillAttribute: DWORD,
    dwFlags: DWORD,
    wShowWindow: u16,
    cbReserved2: u16,
    lpReserved2: *mut u8,
    hStdInput: HANDLE,
    hStdOutput: HANDLE,
    hStdError: HANDLE,
}

#[allow(non_snake_case)]
#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: DWORD,
    dwThreadId: DWORD,
}

#[link(name = "kernel32")]
unsafe extern "system"
{
    fn CreateProcessA(
        lpApplicationName: LPCSTR,
        lpCommandLine: *mut i8,
        lpProcessAttributes: *mut c_void,
        lpThreadAttributes: *mut c_void,
        bInheritHandles: BOOL,
        dwCreationFlags: DWORD,
        lpEnvironment: *mut c_void,
        lpCurrentDirectory: LPCSTR,
        lpStartupInfo: *mut STARTUPINFOA,
        lpProcessInformation: *mut PROCESS_INFORMATION,
    ) -> BOOL;
}

fn main()
{
    let mut dll_path = std::env::current_exe().unwrap();
    dll_path.pop();

    println!("Current path: {:#?}", dll_path);
    let dll_path_buf = dll_path.join("S4_Mod.dll");
    let dll_str = dll_path_buf.to_str().unwrap();
    let dll_cstr = CString::new(dll_str).unwrap();

    println!("Target DLL: {dll_str}");
    let exe_cstr = CString::new("Exe\\S4_Main.exe").unwrap();

    let mut success = 0;
    unsafe
    {
        let mut startup_info: STARTUPINFOA = zeroed();
        startup_info.cb = std::mem::size_of::<STARTUPINFOA>() as DWORD;
        let mut process_info: PROCESS_INFORMATION = zeroed();

        // start in suspended state
        success = CreateProcessA(
            exe_cstr.as_ptr(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
            0,
            null_mut(),
            null_mut(),
            &mut startup_info,
            &mut process_info
        );
    }

    if success == 0
    {
        println!("Failed to start EXE! path: {}", exe_cstr.to_str().unwrap());
    }
}