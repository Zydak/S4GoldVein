use std::{ffi::{CString, c_void}, mem::zeroed, ptr::{null, null_mut}};

type BOOL = i32;
type DWORD = u32;
type HANDLE = *mut c_void;
type LPVOID = *mut c_void;
type LPCSTR = *const i8;

const CREATE_SUSPENDED: DWORD = 0x00000004;
const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const PAGE_READWRITE: DWORD = 0x04;
const INFINITE: DWORD = 0xFFFFFFFF;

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
        lpProcessAttributes: *mut LPVOID,
        lpThreadAttributes: *mut LPVOID,
        bInheritHandles: BOOL,
        dwCreationFlags: DWORD,
        lpEnvironment: *mut LPVOID,
        lpCurrentDirectory: LPCSTR,
        lpStartupInfo: *mut STARTUPINFOA,
        lpProcessInformation: *mut PROCESS_INFORMATION,
    ) -> BOOL;

    fn VirtualAllocEx(hProcess: HANDLE, lpAddress: LPVOID, dwSize: usize, flAllocationType: DWORD, flProtect: DWORD) -> LPVOID;
    fn WriteProcessMemory(hProcess: HANDLE, lpBaseAddress: LPVOID, lpBuffer: *const c_void, nSize: usize, lpNumberOfBytesWritten: *mut usize) -> BOOL;
    fn GetModuleHandleA(lpModuleName: LPCSTR) -> HANDLE;
    fn GetProcAddress(hModule: HANDLE, lpProcName: LPCSTR) -> *mut c_void;

    fn CreateRemoteThread(
        hProcess: HANDLE,
        lpThreadAttributes: *mut c_void,
        dwStackSize: usize,
        lpStartAddress: *mut c_void,
        lpParameter: LPVOID,
        dwCreationFlags: DWORD,
        lpThreadId: *mut DWORD,
    ) -> HANDLE;

    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: DWORD) -> DWORD;
    fn GetExitCodeThread(hThread: HANDLE, lpExitCode: *mut DWORD) -> BOOL;
    fn ResumeThread(hThread: HANDLE) -> DWORD;
    fn CloseHandle(hObject: HANDLE) -> BOOL;

    fn TerminateProcess(hProcess: HANDLE, uExitCode: DWORD) -> BOOL;
}

fn main()
{
    let mut current_path = std::env::current_exe().unwrap();
    current_path.pop();

    println!("Current path: {:#?}", current_path);
    let dll_path_buf = current_path.join("s4_mod.dll");
    let dll_str = dll_path_buf.to_str().unwrap();
    let dll_cstr = CString::new(dll_str).unwrap();

    let exe_path_buf = current_path.join("Exe\\S4_Main.exe");
    let exe_str = exe_path_buf.to_str().unwrap();
    let exe_cstr = CString::new(exe_str).unwrap();

    println!("Target DLL: {dll_str}");
    println!("Target EXE: {exe_str}");

    unsafe
    {
        let mut startup_info: STARTUPINFOA = zeroed();
        startup_info.cb = std::mem::size_of::<STARTUPINFOA>() as DWORD;
        let mut process_info: PROCESS_INFORMATION = zeroed();

        // start in suspended state
        let mut success = CreateProcessA(
            exe_cstr.as_ptr(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
            CREATE_SUSPENDED,
            null_mut(),
            null_mut(),
            &mut startup_info,
            &mut process_info
        );

        if success == 0
        {
            println!("Failed to start EXE! path: {}", exe_cstr.to_str().unwrap());
        }

        println!("Process successfully started in suspended state, pid: {}", process_info.dwProcessId);

        let dll_path_bytes = dll_cstr.as_bytes_with_nul();
        let remote_dll_path_buffer = VirtualAllocEx(
            process_info.hProcess,
            null_mut(),
            dll_path_bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );

        if remote_dll_path_buffer.is_null()
        {
            println!("Virtual alloc failed!");
            TerminateProcess(process_info.hProcess, 1);
            return;
        }

        let mut bytes_written = 0;
        success = WriteProcessMemory(
            process_info.hProcess,
            remote_dll_path_buffer,
            dll_path_bytes.as_ptr() as *const c_void,
            dll_path_bytes.len(),
            &mut bytes_written
        );

        if success == 0
        {
            println!("WriteProcessMemory failed!");
            TerminateProcess(process_info.hProcess, 1);
            return;
        }

        // Locate LoadLibraryA in kernel32.dll
        // NOTE: this looks for LoadLibraryA inside the LAUNCHER executable, but windows uses the same
        // system dll address mappings for all executables(I think?) so this will work anyway, settlers have no ASLR
        // so this should be safe. LoadLibraryA should have the same address in both target and launcher
        // but it's still a todo to find the address of LoadLibraryA inside the S4_Main.exe instead
        // TODO: DEFINITELY fix this before the release because I have no fucking clue how stable this is
        let k32_name = CString::new("kernel32.dll").unwrap();
        let k32 = GetModuleHandleA(k32_name.as_ptr());
        let load_lib_name = CString::new("LoadLibraryA").unwrap();
        let load_lib_addr = GetProcAddress(k32, load_lib_name.as_ptr());

        let remote_thread = CreateRemoteThread(
            process_info.hProcess,
            std::ptr::null_mut(),
            0,
            load_lib_addr,
            remote_dll_path_buffer,
            0,
            std::ptr::null_mut(),
        );

        if !remote_thread.is_null()
        {
            // This can technically deadlock... I think. DllMain shouldn't call any windows api functions
            // listed here: https://learn.microsoft.com/en-us/windows/win32/Dlls/dynamic-link-library-best-practices
            // otherwise this will just freeze, but I think hooking should be more or less safe
            // POTENTIAL TODO? : Don't initialize hooks from DllMain. Fuck knows how else
            WaitForSingleObject(remote_thread, INFINITE);
            let mut load_result = 0;
            GetExitCodeThread(remote_thread, &mut load_result);
            CloseHandle(remote_thread);
            if load_result != 0
            {
                println!("DLL loaded successfully! Hooks should be installed");
            }
            else
            {
                println!("Loading the DLL failed! Hooks not installed");
                TerminateProcess(process_info.hProcess, 1);
                return;
            }
        }
        else
        {
            println!("Failed to start remote thread inside the target app!");
            TerminateProcess(process_info.hProcess, 1);
            return;
        }
        
        println!("Resuming target's main thread...");
        ResumeThread(process_info.hThread);

        WaitForSingleObject(process_info.hProcess, INFINITE);
        CloseHandle(process_info.hThread);
        CloseHandle(process_info.hProcess);
        println!("Target app exited!");
    }
}