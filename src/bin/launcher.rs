#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::VecDeque,
    ffi::{CStr, CString, c_void},
    mem::{size_of, zeroed},
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
};

use eframe::egui;
use windows::Win32::{Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, MAX_PATH, NTSTATUS, SetHandleInformation, WAIT_OBJECT_0,
}, UI::WindowsAndMessaging::{MB_OK, MB_ICONERROR, MessageBoxW}};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_X86, FlushInstructionCache, GetThreadContext, IMAGE_NT_HEADERS32, IMAGE_SECTION_HEADER,
    ReadProcessMemory, WriteProcessMemory,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
    VirtualAllocEx, VirtualFreeEx, VirtualProtectEx,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::SystemServices::{
    IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_EXPORT_DIRECTORY, IMAGE_NT_SIGNATURE,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, CreateRemoteThread, GetExitCodeProcess, GetExitCodeThread, INFINITE,
    PROCESS_BASIC_INFORMATION, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW, SuspendThread,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOA, SHBrowseForFolderA, SHGetPathFromIDListA};
use windows::core::{PCSTR, PCWSTR, PSTR, PWSTR, s};

fn pick_folder(title_text: &str) -> Option<String>
{
    let title = CString::new(title_text).unwrap();
    let mut display_name = [0u8; MAX_PATH as usize];
    let mut path_buf = [0u8; MAX_PATH as usize];

    unsafe
    {
        let mut bi = BROWSEINFOA {
            pszDisplayName: PSTR(display_name.as_mut_ptr()),
            lpszTitle: PCSTR(title.as_ptr() as *const u8),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..zeroed()
        };
        let pidl = SHBrowseForFolderA(&mut bi);
        if pidl.is_null()
        {
            return None;
        }
        let ok = SHGetPathFromIDListA(pidl, &mut path_buf).as_bool();
        CoTaskMemFree(Some(pidl as *const c_void));
        if !ok
        {
            return None;
        }
        let cstr = CStr::from_ptr(path_buf.as_ptr() as *const i8);
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn is_valid_game_folder(path: &str) -> bool
{
    !path.trim().is_empty() && Path::new(path).join("Exe").join("S4_Main.exe").is_file()
}

enum LauncherEvent
{
    Log(String),
    Exited(u32),
}

fn send_log(sender: &Sender<LauncherEvent>, context: &egui::Context, message: impl Into<String>)
{
    let _ = sender.send(LauncherEvent::Log(message.into()));
    context.request_repaint();
}

fn spawn_pipe_reader(read_pipe: HANDLE, sender: Sender<LauncherEvent>, context: egui::Context)
{
    let pipe_raw = read_pipe.0 as usize;
    std::thread::spawn(move ||
    {
        let pipe = HANDLE(pipe_raw as *mut c_void);
        let mut buf = [0u8; 4096];
        let mut pending = Vec::<u8>::new();

        loop
        {
            let mut bytes_read = 0u32;
            let ok = unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut bytes_read), None).is_ok() };
            if !ok || bytes_read == 0
            {
                break;
            }

            pending.extend_from_slice(&buf[..bytes_read as usize]);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n')
            {
                let mut line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                while matches!(line_bytes.last(), Some(b'\n' | b'\r'))
                {
                    line_bytes.pop();
                }
                let line = String::from_utf8_lossy(&line_bytes).into_owned();
                send_log(&sender, &context, line);
            }
        }

        if !pending.is_empty()
        {
            if pending.last() == Some(&b'\r')
            {
                pending.pop();
            }
            let line = String::from_utf8_lossy(&pending).into_owned();
            send_log(&sender, &context, line);
        }

        unsafe { let _ = CloseHandle(pipe); }
    });
}

struct ChildProcess
{
    info: PROCESS_INFORMATION,
    terminate_on_drop: bool,
}

impl Drop for ChildProcess
{
    fn drop(&mut self)
    {
        unsafe
        {
            if self.terminate_on_drop
            {
                let _ = TerminateProcess(self.info.hProcess, 1);
            }
            let _ = CloseHandle(self.info.hThread);
            let _ = CloseHandle(self.info.hProcess);
        }
    }
}

struct RemoteAlloc
{
    process: HANDLE,
    ptr: *mut c_void,
}

impl Drop for RemoteAlloc
{
    fn drop(&mut self)
    {
        if !self.ptr.is_null()
        {
            unsafe { let _ = VirtualFreeEx(self.process, self.ptr, 0, MEM_RELEASE); }
        }
    }
}

fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16>
{
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn read_pod<T: Copy>(bytes: &[u8], offset: usize) -> Result<T, String>
{
    let end = offset.checked_add(size_of::<T>()).ok_or("PE offset overflow")?;
    let slice = bytes.get(offset..end).ok_or_else(|| format!("PE read out of bounds at {offset:#X}"))?;
    Ok(unsafe { std::ptr::read_unaligned(slice.as_ptr() as *const T) })
}

unsafe fn read_remote<T: Copy>(process: HANDLE, addr: usize) -> Result<T, String>
{
    let mut val: T = unsafe { zeroed() };
    unsafe {
        ReadProcessMemory(process, addr as *const c_void, &mut val as *mut T as *mut c_void, size_of::<T>(), None)
    }
    .map_err(|e| format!("ReadProcessMemory({addr:#010X}, {}) failed: {e}", size_of::<T>()))?;
    Ok(val)
}

unsafe fn read_remote_cstr(process: HANDLE, addr: usize) -> Result<String, String>
{
    let mut out = Vec::new();
    for i in 0..256
    {
        let byte: u8 = unsafe { read_remote(process, addr + i)? };
        if byte == 0
        {
            return String::from_utf8(out).map_err(|e| format!("Invalid UTF-8 export name at {addr:#010X}: {e}"));
        }
        out.push(byte);
    }
    Err(format!("Unterminated remote string at {addr:#010X}"))
}

fn rva_to_file_offset(pe: &[u8], rva: u32, sections_off: usize, num_sections: usize) -> Result<usize, String>
{
    for i in 0..num_sections
    {
        let sec: IMAGE_SECTION_HEADER = read_pod(pe, sections_off + i * size_of::<IMAGE_SECTION_HEADER>())?;
        let span = unsafe { sec.Misc.VirtualSize }.max(sec.SizeOfRawData);
        if rva >= sec.VirtualAddress && rva < sec.VirtualAddress.saturating_add(span)
        {
            return Ok((sec.PointerToRawData + (rva - sec.VirtualAddress)) as usize);
        }
    }
    Err(format!("PE RVA {rva:#X} outside all sections"))
}

fn find_pe_export_rva(pe: &[u8], export_name: &str) -> Result<u32, String>
{
    let dos: IMAGE_DOS_HEADER = read_pod(pe, 0)?;
    if dos.e_magic != IMAGE_DOS_SIGNATURE
    {
        return Err("Invalid DLL: missing MZ signature".to_string());
    }
    let nt: IMAGE_NT_HEADERS32 = read_pod(pe, dos.e_lfanew as usize)?;
    if nt.Signature != IMAGE_NT_SIGNATURE
    {
        return Err("Invalid DLL: missing PE signature".to_string());
    }

    let exp_dir = nt.OptionalHeader.DataDirectory[0];
    if exp_dir.VirtualAddress == 0
    {
        return Err("DLL has no export directory".to_string());
    }

    let sections_off = dos.e_lfanew as usize + 24 + nt.FileHeader.SizeOfOptionalHeader as usize;
    let num_sec = nt.FileHeader.NumberOfSections as usize;
    let exp_off = rva_to_file_offset(pe, exp_dir.VirtualAddress, sections_off, num_sec)?;
    let exp: IMAGE_EXPORT_DIRECTORY = read_pod(pe, exp_off)?;

    let funcs_off = rva_to_file_offset(pe, exp.AddressOfFunctions, sections_off, num_sec)?;
    let names_off = rva_to_file_offset(pe, exp.AddressOfNames, sections_off, num_sec)?;
    let ords_off = rva_to_file_offset(pe, exp.AddressOfNameOrdinals, sections_off, num_sec)?;

    for i in 0..exp.NumberOfNames as usize
    {
        let name_rva: u32 = read_pod(pe, names_off + i * 4)?;
        let name_off = rva_to_file_offset(pe, name_rva, sections_off, num_sec)?;
        let end = pe[name_off..].iter().position(|&b| b == 0).ok_or("Unterminated export name")?;
        if pe[name_off..name_off + end] == *export_name.as_bytes()
        {
            let ord: u16 = read_pod(pe, ords_off + i * 2)?;
            let func_rva: u32 = read_pod(pe, funcs_off + ord as usize * 4)?;
            if func_rva >= exp_dir.VirtualAddress && func_rva < exp_dir.VirtualAddress.saturating_add(exp_dir.Size)
            {
                return Err(format!("Export '{export_name}' is unexpectedly forwarded"));
            }
            return Ok(func_rva);
        }
    }

    Err(format!("Export '{export_name}' not found in DLL"))
}

unsafe fn find_remote_image_base_and_oep(process: HANDLE) -> Result<(usize, usize), String>
{
    type NtQueryInformationProcessFn =
        unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> NTSTATUS;

    let ntdll = unsafe { GetModuleHandleA(s!("ntdll.dll")) }.map_err(|e| format!("GetModuleHandleA(ntdll) failed: {e}"))?;
    let proc_ptr = unsafe { GetProcAddress(ntdll, s!("NtQueryInformationProcess")) }
        .ok_or("NtQueryInformationProcess not found in ntdll.dll")?;
    let nt_query: NtQueryInformationProcessFn = unsafe { std::mem::transmute(proc_ptr) };

    let mut pbi: PROCESS_BASIC_INFORMATION = unsafe { zeroed() };
    let status = unsafe { nt_query(process, 0, &mut pbi as *mut _ as *mut c_void, size_of::<PROCESS_BASIC_INFORMATION>() as u32, std::ptr::null_mut()) };
    if status.0 < 0 || pbi.PebBaseAddress.is_null()
    {
        return Err(format!("NtQueryInformationProcess failed (NTSTATUS={:#010X})", status.0));
    }

    // 32-bit PEB.ImageBaseAddress is at offset 0x08.
    let image_base = unsafe { read_remote::<u32>(process, pbi.PebBaseAddress as usize + 0x08)? } as usize;
    let dos: IMAGE_DOS_HEADER = unsafe { read_remote(process, image_base)? };
    if dos.e_magic != IMAGE_DOS_SIGNATURE
    {
        return Err(format!("Remote image at {image_base:#010X} missing MZ header"));
    }
    let nt: IMAGE_NT_HEADERS32 = unsafe { read_remote(process, image_base + dos.e_lfanew as usize)? };
    if nt.Signature != IMAGE_NT_SIGNATURE
    {
        return Err(format!("Remote PE header at {image_base:#010X} invalid"));
    }
    let entry_rva = nt.OptionalHeader.AddressOfEntryPoint as usize;
    if entry_rva == 0
    {
        return Err("Remote executable has AddressOfEntryPoint == 0".to_string());
    }
    Ok((image_base, image_base + entry_rva))
}

unsafe fn find_remote_module_base(pid: u32, module_name: &str) -> Result<usize, String>
{
    let snapshot = (0..10)
        .find_map(|_| match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }
        {
            Ok(h) => Some(Ok(h)),
            Err(e) if e.code().0 as u32 == 0x8007_0018 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
                None
            }
            Err(e) => Some(Err(format!("CreateToolhelp32Snapshot failed for pid {pid}: {e}"))),
        })
        .unwrap_or_else(|| Err(format!("CreateToolhelp32Snapshot timed out for pid {pid}")))?;

    struct SnapGuard(HANDLE);
    impl Drop for SnapGuard { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }
    let _guard = SnapGuard(snapshot);

    let mut entry = MODULEENTRY32W { dwSize: size_of::<MODULEENTRY32W>() as u32, ..unsafe { zeroed() } };
    if unsafe { Module32FirstW(snapshot, &mut entry) }.is_ok()
    {
        loop
        {
            let len = entry.szModule.iter().position(|&c| c == 0).unwrap_or(entry.szModule.len());
            if String::from_utf16_lossy(&entry.szModule[..len]).eq_ignore_ascii_case(module_name)
            {
                return Ok(entry.modBaseAddr as usize);
            }
            if unsafe { Module32NextW(snapshot, &mut entry) }.is_err()
            {
                break;
            }
        }
    }

    Err(format!("Module '{module_name}' not loaded in pid {pid}"))
}

unsafe fn find_remote_export(process: HANDLE, pid: u32, module_base: usize, export_name: &str, depth: u8) -> Result<usize, String>
{
    if depth > 2
    {
        return Err(format!("Too many export forward hops resolving '{export_name}'"));
    }
    let dos: IMAGE_DOS_HEADER = unsafe { read_remote(process, module_base)? };
    let nt: IMAGE_NT_HEADERS32 = unsafe { read_remote(process, module_base + dos.e_lfanew as usize)? };
    let exp_dir = nt.OptionalHeader.DataDirectory[0];
    if dos.e_magic != IMAGE_DOS_SIGNATURE || nt.Signature != IMAGE_NT_SIGNATURE || exp_dir.VirtualAddress == 0
    {
        return Err(format!("Invalid remote PE / missing export directory at {module_base:#010X}"));
    }

    let exp: IMAGE_EXPORT_DIRECTORY = unsafe { read_remote(process, module_base + exp_dir.VirtualAddress as usize)? };
    let funcs = module_base + exp.AddressOfFunctions as usize;
    let names = module_base + exp.AddressOfNames as usize;
    let ords = module_base + exp.AddressOfNameOrdinals as usize;

    for i in 0..exp.NumberOfNames as usize
    {
        let name_rva: u32 = unsafe { read_remote(process, names + i * 4)? };
        if unsafe { read_remote_cstr(process, module_base + name_rva as usize)? } == export_name
        {
            let ord: u16 = unsafe { read_remote(process, ords + i * 2)? };
            let func_rva: u32 = unsafe { read_remote(process, funcs + ord as usize * 4)? };
            if func_rva >= exp_dir.VirtualAddress && func_rva < exp_dir.VirtualAddress.saturating_add(exp_dir.Size)
            {
                let fwd = unsafe { read_remote_cstr(process, module_base + func_rva as usize)? };
                let (fwd_dll, fwd_sym) = fwd.split_once('.').ok_or_else(|| format!("Invalid export forwarder '{fwd}'"))?;
                let dll_name = if fwd_dll.to_ascii_lowercase().ends_with(".dll") { fwd_dll.to_string() } else { format!("{fwd_dll}.dll") };
                let fwd_base = unsafe { find_remote_module_base(pid, &dll_name)? };
                return unsafe { find_remote_export(process, pid, fwd_base, fwd_sym, depth + 1) };
            }
            return Ok(module_base + func_rva as usize);
        }
    }

    Err(format!("Export '{export_name}' not found in remote module {module_base:#010X}"))
}

unsafe fn trap_at_oep_and_restore<F>(process: HANDLE, thread: HANDLE, oep: usize, while_at_oep: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    let orig_oep: [u8; 2] = unsafe { read_remote(process, oep)? };
    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    unsafe { VirtualProtectEx(process, oep as *const c_void, 2, PAGE_EXECUTE_READWRITE, &mut old_protect) }
        .map_err(|e| format!("VirtualProtectEx(OEP RWX) failed: {e}"))?;

    let trap: [u8; 2] = [0xEB, 0xFE];
    unsafe { WriteProcessMemory(process, oep as *const c_void, trap.as_ptr() as *const c_void, 2, None) }
        .map_err(|e| format!("WriteProcessMemory(OEP trap) failed: {e}"))?;
    let _ = unsafe { FlushInstructionCache(process, Some(oep as *const c_void), 2) };

    if unsafe { ResumeThread(thread) } == u32::MAX
    {
        return Err(format!("ResumeThread failed starting OEP trap: {}", std::io::Error::last_os_error()));
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop
    {
        if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0
        {
            let mut exit_code = 0u32;
            let _ = unsafe { GetExitCodeProcess(process, &mut exit_code) };
            return Err(format!("S4_Main.exe exited ({exit_code:#010X}) before reaching OEP {oep:#010X}"));
        }
        if unsafe { SuspendThread(thread) } == u32::MAX
        {
            return Err(format!("SuspendThread failed: {}", std::io::Error::last_os_error()));
        }

        let mut ctx = CONTEXT { ContextFlags: CONTEXT_CONTROL_X86, ..unsafe { zeroed() } };
        if let Err(e) = unsafe { GetThreadContext(thread, &mut ctx) }
        {
            unsafe { ResumeThread(thread) };
            return Err(format!("GetThreadContext failed: {e}"));
        }
        if ctx.Eip == oep as u32
        {
            break;
        }
        unsafe { ResumeThread(thread) };
        if std::time::Instant::now() >= deadline
        {
            return Err(format!("Timed out waiting for OEP {oep:#010X} (last EIP={:#010X})", ctx.Eip));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    // Restore original OEP bytes immediately while the main thread is parked cleanly at OEP.
    unsafe { WriteProcessMemory(process, oep as *const c_void, orig_oep.as_ptr() as *const c_void, 2, None) }
        .map_err(|e| format!("WriteProcessMemory(restore OEP) failed: {e}"))?;
    let mut dummy = PAGE_PROTECTION_FLAGS(0);
    let _ = unsafe { VirtualProtectEx(process, oep as *const c_void, 2, old_protect, &mut dummy) };
    let _ = unsafe { FlushInstructionCache(process, Some(oep as *const c_void), 2) };

    while_at_oep()
}

unsafe fn run_remote_thread(process: HANDLE, start_addr: usize, param: *mut c_void, label: &str) -> Result<u32, String>
{
    type ThreadStart = unsafe extern "system" fn(*mut c_void) -> u32;
    let start_fn: ThreadStart = unsafe { std::mem::transmute(start_addr) };
    let thread = unsafe { CreateRemoteThread(process, None, 0, Some(start_fn), Some(param), 0, None) }
        .map_err(|e| format!("CreateRemoteThread({label}) failed: {e}"))?;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }
    let _guard = HandleGuard(thread);

    unsafe { WaitForSingleObject(thread, INFINITE) };
    let mut exit_code = 0u32;
    unsafe { GetExitCodeThread(thread, &mut exit_code) }
        .map_err(|e| format!("GetExitCodeThread({label}) failed: {e}"))?;
    Ok(exit_code)
}

fn run_launch(settings: &LauncherSettings, queue_sender: &Sender<LauncherEvent>, context: &egui::Context) -> Result<u32, String>
{
    let mut current_path = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    current_path.pop();
    let dll_path_buf = current_path.join("GoldVeinMod.dll");
    let exe_path = Path::new(&settings.directory).join("Exe").join("S4_Main.exe");

    send_log(queue_sender, context, format!("[LAUNCHER] Game dir: {}", settings.directory));
    send_log(queue_sender, context, format!("[LAUNCHER] Target DLL: {}", dll_path_buf.display()));
    send_log(queue_sender, context, format!("[LAUNCHER] Target EXE: {}", exe_path.display()));
    send_log(
        queue_sender,
        context,
        format!(
            "[LAUNCHER] Settings: res={}x{}, window_mode={}, dx11={}, in_game_hd={}, center_zoom={}, skip_trailers={}, shadows={}, ui={}, unlock_campaigns={}",
            settings.resolution_width,
            settings.resolution_height,
            settings.window_mode.as_env_str(),
            settings.dx11_presenter,
            settings.in_game_resolution,
            settings.center_zoom,
            settings.skip_intro_trailers,
            settings.transparent_shadows,
            settings.transparent_ui,
            settings.unlock_campaigns
        ),
    );

    if !dll_path_buf.is_file()
    {
        return Err(format!("Payload DLL not found on disk: {}", dll_path_buf.display()));
    }
    let dll_bytes = std::fs::read(&dll_path_buf).map_err(|e| format!("Failed reading '{}': {e}", dll_path_buf.display()))?;
    let init_mod_rva = find_pe_export_rva(&dll_bytes, "init_mod")?;

    let exe_dir = Path::new(&settings.directory).join("Exe");
    for required in ["S4_Main.exe", "GfxEngine.dll", "GuiEngine2.dll"]
    {
        let p = exe_dir.join(required);
        if !p.is_file()
        {
            return Err(format!("Required game file missing: {}", p.display()));
        }
    }

    unsafe
    {
        let mut read_pipe = HANDLE::default();
        let mut write_pipe = HANDLE::default();
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        CreatePipe(&mut read_pipe, &mut write_pipe, Some(&sa), 0).map_err(|e| format!("CreatePipe failed: {e}"))?;
        if let Err(e) = SetHandleInformation(read_pipe, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
        {
            let _ = CloseHandle(read_pipe);
            let _ = CloseHandle(write_pipe);
            return Err(format!("SetHandleInformation failed: {e}"));
        }
        // Only write_pipe should be inherited by the child process.
        SetHandleInformation(read_pipe, HANDLE_FLAG_INHERIT.0, windows::Win32::Foundation::HANDLE_FLAGS(0))
            .map_err(|e| format!("SetHandleInformation(read_pipe) failed: {e}"))?;

        std::env::set_var("S4_RES_W", settings.resolution_width.to_string());
        std::env::set_var("S4_RES_H", settings.resolution_height.to_string());
        std::env::set_var("S4_WINDOW_MODE", settings.window_mode.as_env_str());
        std::env::set_var("S4_DX11_PRESENTER", settings.dx11_presenter.to_string());
        std::env::set_var("S4_IN_GAME_RESOLUTION", settings.in_game_resolution.to_string());
        std::env::set_var("S4_CENTER_ZOOM", settings.center_zoom.to_string());
        std::env::set_var("S4_SKIP_TRAILERS", settings.skip_intro_trailers.to_string());
        std::env::set_var("S4_TRANSPARENT_SHADOWS", settings.transparent_shadows.to_string());
        std::env::set_var("S4_TRANSPARENT_UI", settings.transparent_ui.to_string());
        std::env::set_var("S4_UNLOCK_CAMPAIGNS", settings.unlock_campaigns.to_string());
        let counts_csv = settings
            .campaign_unlock_counts
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(",");
        std::env::set_var("S4_CAMPAIGN_COUNTS", counts_csv);

        let exe_wide = to_wide_null(exe_path.as_os_str());
        let dir_wide = to_wide_null(Path::new(&settings.directory).as_os_str());
        let mut startup_info = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdOutput: write_pipe,
            hStdError: write_pipe,
            ..zeroed()
        };
        let mut process_info = PROCESS_INFORMATION::default();
        let create_res = CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR::null()),
            None,
            None,
            true,
            CREATE_SUSPENDED,
            None,
            PCWSTR(dir_wide.as_ptr()),
            &mut startup_info,
            &mut process_info,
        );
        let _ = CloseHandle(write_pipe);
        if let Err(e) = create_res
        {
            let _ = CloseHandle(read_pipe);
            return Err(format!("CreateProcessW failed for {}: {e}", exe_path.display()));
        }

        let mut child = ChildProcess { info: process_info, terminate_on_drop: true };
        spawn_pipe_reader(read_pipe, queue_sender.clone(), context.clone());
        send_log(queue_sender, context, format!("[LAUNCHER] Started suspended, pid: {}", child.info.dwProcessId));

        let (image_base, oep) = find_remote_image_base_and_oep(child.info.hProcess)?;
        send_log(queue_sender, context, format!("[LAUNCHER] Remote S4_Main base={image_base:#010X}, OEP={oep:#010X}"));

        // It would be much easier to just create the process in suspended state, load the DLL, and hook everything inside DllMain,
        // unfortunately this may potentially deadlock (https://learn.microsoft.com/en-us/windows/win32/Dlls/dynamic-link-library-best-practices)
        // so instead of that, make the DllMain do absolutely nothing, wait for windows to initialize everything and
        // release the lock, then plant an oep trap and call a specially exported function named init_mod from our dll.
        trap_at_oep_and_restore(child.info.hProcess, child.info.hThread, oep, ||
        {
            send_log(queue_sender, context, "[LAUNCHER] Target reached OEP; OS loader initialized and OEP restored");

            let k32_base = find_remote_module_base(child.info.dwProcessId, "kernel32.dll")?;
            let load_lib_w = find_remote_export(child.info.hProcess, child.info.dwProcessId, k32_base, "LoadLibraryW", 0)?;
            send_log(queue_sender, context, format!("[LAUNCHER] Remote kernel32={k32_base:#010X}, LoadLibraryW={load_lib_w:#010X}"));

            let dll_wide = to_wide_null(dll_path_buf.as_os_str());
            let dll_bytes_len = dll_wide.len() * 2;
            let remote_buf = RemoteAlloc {
                process: child.info.hProcess,
                ptr: VirtualAllocEx(child.info.hProcess, None, dll_bytes_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE),
            };
            if remote_buf.ptr.is_null()
            {
                return Err(format!("VirtualAllocEx failed: {}", std::io::Error::last_os_error()));
            }
            WriteProcessMemory(child.info.hProcess, remote_buf.ptr, dll_wide.as_ptr() as *const c_void, dll_bytes_len, None)
                .map_err(|e| format!("WriteProcessMemory(DLL path) failed: {e}"))?;

            let remote_dll_base = run_remote_thread(child.info.hProcess, load_lib_w, remote_buf.ptr, "LoadLibraryW")?;
            if remote_dll_base == 0
            {
                return Err("LoadLibraryW returned 0 (GoldVeinMod.dll or a dependent runtime DLL could not be loaded)".to_string());
            }
            send_log(queue_sender, context, format!("[LAUNCHER] GoldVeinMod.dll loaded at {remote_dll_base:#010X}"));

            let remote_init_mod = remote_dll_base as usize + init_mod_rva as usize;
            let init_ok = run_remote_thread(child.info.hProcess, remote_init_mod, std::ptr::null_mut(), "init_mod")?;
            if init_ok == 0
            {
                return Err("init_mod returned 0 (hook initialization failed)".to_string());
            }
            Ok(())
        })?;

        send_log(queue_sender, context, "[LAUNCHER] init_mod completed; resuming S4_Main.exe from OEP...");
        if ResumeThread(child.info.hThread) == u32::MAX
        {
            return Err(format!("ResumeThread failed: {}", std::io::Error::last_os_error()));
        }
        child.terminate_on_drop = false;

        WaitForSingleObject(child.info.hProcess, INFINITE);
        let mut exit_code = 0u32;
        let _ = GetExitCodeProcess(child.info.hProcess, &mut exit_code);
        Ok(exit_code)
    }
}

fn launch_game(launcher_settings: LauncherSettings, queue_sender: Sender<LauncherEvent>, context: egui::Context)
{
    let exit_code = match run_launch(&launcher_settings, &queue_sender, &context)
    {
        Ok(code) => code,
        Err(err) =>
        {
            send_log(&queue_sender, &context, format!("[ERROR] {err}"));
            1
        }
    };
    let _ = queue_sender.send(LauncherEvent::Exited(exit_code));
    context.request_repaint();
}

#[derive(PartialEq)]
enum Tab
{
    Patches,
    Campaigns,
    Console
}

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
enum WindowMode
{
    #[default]
    Auto,
    Windowed,
    Borderless,
}

impl WindowMode
{
    fn as_env_str(self) -> &'static str
    {
        match self
        {
            WindowMode::Auto => "auto",
            WindowMode::Windowed => "windowed",
            WindowMode::Borderless => "borderless",
        }
    }
}

const CAMPAIGN_COUNT: usize = 15;
const CAMPAIGN_MAX_MISSIONS: [u8; CAMPAIGN_COUNT] = [
    3, 3, 3, 12,
    5, 5, 5, 3, 3, 1,
    4, 4, 4, 4, 12,
];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct LauncherSettings
{
    resolution_index: usize,
    resolution_width: u32,
    resolution_height: u32,
    window_mode: WindowMode,
    dx11_presenter: bool,
    in_game_resolution: bool,
    center_zoom: bool,
    skip_intro_trailers: bool,
    transparent_shadows: bool,
    transparent_ui: bool,
    unlock_campaigns: bool,
    campaign_unlock_counts: [u8; CAMPAIGN_COUNT],
    directory: String
}

impl Default for LauncherSettings
{
    fn default() -> Self
    {
        Self
        {
            resolution_index: 1,
            resolution_width: 1920,
            resolution_height: 1080,
            window_mode: WindowMode::Auto,
            dx11_presenter: true,
            in_game_resolution: true,
            center_zoom: true,
            skip_intro_trailers: true,
            transparent_shadows: true,
            transparent_ui: true,
            unlock_campaigns: true,
            campaign_unlock_counts: CAMPAIGN_MAX_MISSIONS,
            directory: String::new()
        }
    }
}

const MAX_LOG_LINES: usize = 2000;

struct LauncherGui
{
    game_running: bool,
    tab: Tab,
    launcher_settings: LauncherSettings,
    patch_filter: String,
    logs: VecDeque<String>,
    log_receiver: Option<Receiver<LauncherEvent>>,
}

impl LauncherGui
{
    fn new(creation_context: &eframe::CreationContext<'_>) -> Self
    {
        let mut visuals = egui::Visuals::dark();

        visuals.selection.bg_fill = egui::Color32::from_rgb(75, 75, 75);
        visuals.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(230, 230, 230));
        visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(65, 65, 65);
        visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(65, 65, 65);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(140, 140, 140));
        visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(85, 85, 85);
        visuals.widgets.active.bg_fill = egui::Color32::from_rgb(85, 85, 85);
        visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(180, 180, 180));

        creation_context.egui_ctx.set_theme(egui::Theme::Dark);
        creation_context.egui_ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
        creation_context.egui_ctx.set_visuals_of(egui::Theme::Light, visuals);

        let mut current_path = std::env::current_exe().unwrap();
        current_path.pop();
        let config_path = current_path.join("GoldVein.conf");
        let launcher_settings = match std::fs::read_to_string(config_path)
        {
            Ok(contents) =>
            {
                serde_json::from_str(&contents).unwrap_or_default()
            }
            Err(_) =>
            {
                LauncherSettings::default()
            }
        };

        Self {
            game_running: false,
            tab: Tab::Patches,
            launcher_settings,
            patch_filter: String::new(),
            logs: VecDeque::from([String::from("Console Started")]),
            log_receiver: None
        }
    }

    fn push_log(logs: &mut VecDeque<String>, line: impl Into<String>)
    {
        while logs.len() >= MAX_LOG_LINES
        {
            logs.pop_front();
        }
        logs.push_back(line.into());
    }

    fn save_config(&self)
    {
        let json = serde_json::to_string_pretty(&self.launcher_settings).expect("Failed to serialize launcher settings");
        let mut current_path = std::env::current_exe().unwrap();
        current_path.pop();
        let config_path = current_path.join("GoldVein.conf");
        std::fs::write(config_path, json).expect("Failed to write launcher settings file");
    }

    fn draw_top_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::Panel::top("header").show(ui, |ui|
        {
            ui.add_space(4.0);
            ui.add_space(6.0);
            ui.add_enabled_ui(!self.game_running, |ui|
            {
                ui.horizontal(|ui|
                {
                    ui.selectable_value(&mut self.tab, Tab::Patches, "Patches");
                    ui.selectable_value(&mut self.tab, Tab::Campaigns, "Campaigns");
                    ui.selectable_value(&mut self.tab, Tab::Console, "Console");
                });
            });
            ui.add_space(2.0);
        });
    }

    fn draw_main_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::CentralPanel::default().show(ui, |ui|
        {
            if self.game_running
            {
                self.tab = Tab::Console
            }
            match self.tab
            {
                Tab::Patches => { self.draw_patches_tab(ui); }
                Tab::Campaigns => { self.draw_campaigns_tab(ui); }
                Tab::Console => { self.draw_console_tab(ui); }
            }
        });
    }

    fn draw_bottom_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::Panel::bottom("footer").show(ui, |ui|
        {
            ui.add_space(4.0);
            let valid_path = is_valid_game_folder(&self.launcher_settings.directory);

            ui.horizontal(|ui|
            {
                ui.label("Game Folder:");
                let browse_w = 76.0;
                let text_w = (ui.available_width() - browse_w - ui.spacing().item_spacing.x).max(80.0);
                ui.add_enabled(
                    !self.game_running,
                    egui::TextEdit::singleline(&mut self.launcher_settings.directory)
                        .desired_width(text_w)
                        .hint_text("Select Settlers 4 Gold folder...")
                );
                if ui.add_enabled(!self.game_running, egui::Button::new("Browse...")).clicked()
                {
                    if let Some(picked) = pick_folder("Select Settlers 4 Gold folder")
                    {
                        self.launcher_settings.directory = picked;
                    }
                }
            });

            ui.vertical_centered(|ui|
            {
                if self.launcher_settings.directory.trim().is_empty()
                {
                    ui.label(egui::RichText::new("Select the Settlers 4 Gold root folder (contains Exe\\S4_Main.exe)").small().weak());
                }
                else if valid_path
                {
                    ui.label(egui::RichText::new("Valid Settlers 4 folder (Exe\\S4_Main.exe found)").color(egui::Color32::from_rgb(120, 210, 140)));
                }
                else
                {
                    ui.label(egui::RichText::new("Invalid folder: Exe\\S4_Main.exe not found").color(egui::Color32::from_rgb(235, 100, 100)));
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui|
            {
                let reset_width = 72.0;
                let launch_width = 176.0;
                let spacing = ui.spacing().item_spacing.x;
                let total_width = reset_width + spacing + launch_width;
                ui.add_space(((ui.available_width() - total_width) * 0.5).max(0.0));

                let label = if self.game_running
                {
                    "GAME RUNNING..."
                }
                else
                {
                    "LAUNCH SETTLERS 4"
                };
    
                let reset_btn = egui::Button::new(egui::RichText::new("Reset"))
                .min_size(egui::vec2(reset_width, 28.0))
                .corner_radius(6.0);
    
                let launch_btn = egui::Button::new(egui::RichText::new(label))
                .min_size(egui::vec2(launch_width, 28.0))
                .corner_radius(6.0);

                if ui.add_enabled(!self.game_running, reset_btn).clicked()
                {
                    self.launcher_settings = LauncherSettings::default();
                }
    
                if ui.add_enabled(!self.game_running && valid_path, launch_btn).clicked()
                {
                    let (sender, receiver) = mpsc::channel();
                    self.log_receiver = Some(receiver);
                    self.game_running = true;
                    self.tab = Tab::Console;
                    let ctx = ui.ctx().clone();
                    let settings = self.launcher_settings.clone();
                    std::thread::spawn(move || launch_game(settings, sender, ctx));
                }
            });
            ui.add_space(4.0);
        });
    }

    fn draw_patches_tab(&mut self, ui: &mut egui::Ui)
    {
        ui.columns(2, |columns|
        {
            columns[0].group(|ui|
            {
                ui.heading("Display");
                ui.add_space(6.0);

                egui::ScrollArea::vertical().id_salt("Left").auto_shrink([false, false]).show(ui, |ui|
                {
                    let resolutions = [
                        ("1280 x 720", 1280, 720),
                        ("1920 x 1080", 1920, 1080),
                        ("2560 x 1440", 2560, 1440),
                        ("3840 x 2160", 3840, 2160),
                        ("Custom", 0, 0),
                    ];

                    egui::ComboBox::from_label("Resolution")
                        .selected_text(resolutions[self.launcher_settings.resolution_index].0)
                        .show_ui(ui, |ui|
                        {
                            for (i, (label, _, _)) in resolutions.iter().enumerate()
                            {
                                ui.selectable_value(&mut self.launcher_settings.resolution_index, i, *label);
                            }
                        });

                    if self.launcher_settings.resolution_index == resolutions.len() - 1
                    {
                        ui.horizontal(|ui|
                        {
                            ui.label("Custom:");
                            ui.add(egui::DragValue::new(&mut self.launcher_settings.resolution_width).range(800..=3840).suffix(" px"));
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut self.launcher_settings.resolution_height).range(600..=2160).suffix(" px"));
                        });
                    }
                    else
                    {
                        self.launcher_settings.resolution_width = resolutions[self.launcher_settings.resolution_index].1;
                        self.launcher_settings.resolution_height = resolutions[self.launcher_settings.resolution_index].2;
                    }

                    ui.add_space(6.0);
                    ui.label("Window Mode");
                    ui.horizontal(|ui|
                    {
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Borderless, "Borderless");
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Windowed, "Windowed");
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Auto, "Auto");
                    });
                    ui.label(egui::RichText::new("In Auto mode, toggle Windowed / Borderless in-game with F11 or Alt+Enter.").weak());
                    ui.label(egui::RichText::new("If you're running a tiling manager like i3 or dwm, please launch in Borderless mode.").weak());
                });
            });

            columns[1].group(|ui|
            {
                ui.horizontal(|ui|
                {
                    ui.label("Filter patches:");
                    ui.add(egui::TextEdit::singleline(&mut self.patch_filter).hint_text("type e.g. zoom, dx11..."));
                });
                ui.add_space(8.0);

                let filter = self.patch_filter.to_lowercase();
                let matches = |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);

                egui::ScrollArea::vertical().id_salt("Right").auto_shrink([false, false]).show(ui, |ui|
                {
                    if matches("In Game Resolution")
                    {
                        Self::toggle_row(
                            ui,
                            "In Game Resolution",
                            "Modifies resolution in game",
                            &mut self.launcher_settings.in_game_resolution
                        );
                    }
                    if matches("Center Zoom Fix")
                    {
                        Self::toggle_row(
                            ui,
                            "Center Zoom Fix",
                            "Makes zoom centered on screen",
                            &mut self.launcher_settings.center_zoom
                        );
                    }
                    if matches("Skip Intro Trailers")
                    {
                        Self::toggle_row(
                            ui,
                            "Skip Intro Trailers",
                            "Disables into trailers",
                            &mut self.launcher_settings.skip_intro_trailers
                        );
                    }
                    if matches("Transparent shadows")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent shadows",
                            "Enables shadow transparency instead of dithering",
                            &mut self.launcher_settings.transparent_shadows
                        );
                    }
                    if matches("Transparent UI")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent UI",
                            "Enables UI transparency instead of dithering",
                            &mut self.launcher_settings.transparent_ui
                        );
                    }
                    if matches("Unlock Campaign Missions")
                    {
                        Self::toggle_row(
                            ui,
                            "Unlock Campaign Missions",
                            "Overrides unlocked mission counts (configure in Campaigns tab)",
                            &mut self.launcher_settings.unlock_campaigns
                        );
                    }
                });
            });
        });
    }

    fn draw_campaigns_tab(&mut self, ui: &mut egui::Ui)
    {
        ui.horizontal(|ui|
        {
            ui.checkbox(&mut self.launcher_settings.unlock_campaigns, "Enable campaign unlock override");
            if ui.button("Unlock All").clicked()
            {
                self.launcher_settings.unlock_campaigns = true;
                self.launcher_settings.campaign_unlock_counts = CAMPAIGN_MAX_MISSIONS;
            }
            if ui.button("Mission 1 Only").clicked()
            {
                for (i, slot) in self.launcher_settings.campaign_unlock_counts.iter_mut().enumerate()
                {
                    *slot = if i + 1 == 10 { 0 } else { 1 };
                }
            }
        });
        ui.label(egui::RichText::new("Mission wins still save normally to Config\\MiscData2.cfg.").weak());
        ui.add_space(6.0);

        let groups: [(&str, &[(usize, &str)]); 3] = [
            ("Base Game", &[(0, "Roman"), (1, "Viking"), (2, "Maya"), (3, "Dark Tribe")]),
            (
                "Mission CD: The New World",
                &[
                    (4, "Roman"),
                    (5, "Viking"),
                    (6, "Maya"),
                    (7, "Settlement"),
                    (8, "Conflict"),
                    (9, "Bonus Mission"),
                ],
            ),
            (
                "Add-On: The Trojans",
                &[(10, "Roman"), (11, "Viking"), (12, "Maya"), (13, "Settle"), (14, "Trojans")],
            ),
        ];

        egui::ScrollArea::vertical().id_salt("Campaigns").auto_shrink([false, false]).show(ui, |ui|
        {
            ui.add_enabled_ui(self.launcher_settings.unlock_campaigns, |ui|
            {
                for (group_title, items) in groups
                {
                    ui.group(|ui|
                    {
                        ui.strong(group_title);
                        ui.add_space(4.0);
                        egui::Grid::new(group_title).num_columns(2).spacing([16.0, 6.0]).show(ui, |ui|
                        {
                            for &(idx, name) in items
                            {
                                let max_val = CAMPAIGN_MAX_MISSIONS[idx];
                                ui.label(name);
                                if idx == 9
                                {
                                    let mut unlocked = self.launcher_settings.campaign_unlock_counts[idx] != 0;
                                    if ui.checkbox(&mut unlocked, "Unlocked").changed()
                                    {
                                        self.launcher_settings.campaign_unlock_counts[idx] = u8::from(unlocked);
                                    }
                                }
                                else
                                {
                                    let val = &mut self.launcher_settings.campaign_unlock_counts[idx];
                                    *val = (*val).clamp(1, max_val);
                                    ui.add(
                                        egui::Slider::new(val, 1..=max_val)
                                            .suffix(format!(" / {max_val}")),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                    });
                    ui.add_space(6.0);
                }
            });
        });
    }

    fn draw_console_tab(&mut self, ui: &mut egui::Ui)
    {
        ui.horizontal(|ui|
        {
            ui.heading("Launcher Log");
            if ui.button("Export Log").clicked()
            {
                let path = std::env::current_exe()
                    .ok()
                    .and_then(|mut p|
                    {
                        p.pop();
                        Some(p.join("s4_launcher_log.txt"))
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from("s4_launcher_log.txt"));
                let content = self.logs.make_contiguous().join("\n");
                match std::fs::write(&path, content)
                {
                    Ok(()) => Self::push_log(&mut self.logs, format!("[LAUNCHER] Exported log to {}", path.display())),
                    Err(e) => Self::push_log(&mut self.logs, format!("[ERROR] Failed to export log: {e}")),
                }
            }
        });
        ui.add_space(4.0);
        egui::Frame::dark_canvas(ui.style()).show(ui, |ui|
        {
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui|
            {
                for line in &self.logs
                {
                    ui.label(egui::RichText::new(line).monospace().size(12.0));
                }
            });
        });
    }

    fn toggle_row(ui: &mut egui::Ui, title: &str, desc: &str, value: &mut bool)
    {
        ui.horizontal(|ui|
        {
            let desired = egui::vec2(38.0, 20.0);
            let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
            if resp.clicked()
            {
                *value = !*value;
            }

            let how_on = ui.ctx().animate_bool_responsive(resp.id, *value);
            let bg = egui::Color32::from_rgb(50, 50, 50).lerp_to_gamma(egui::Color32::from_rgb(100, 100, 100), how_on);
            ui.painter().rect_filled(rect, 10.0, bg);
            let knob_x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), how_on);
            ui.painter().circle_filled(egui::pos2(knob_x, rect.center().y), 7.5, egui::Color32::WHITE);

            ui.vertical(|ui|
            {
                ui.strong(title);
                ui.label(egui::RichText::new(desc));
            });
        });
        ui.add_space(4.0);
    }
}

impl eframe::App for LauncherGui
{
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame)
    {
        let mut exited_code = None;
        if let Some(receiver) = &self.log_receiver
        {
            while let Ok(ev) = receiver.try_recv()
            {
                match ev
                {
                    LauncherEvent::Log(line) => Self::push_log(&mut self.logs, line),
                    LauncherEvent::Exited(code) => exited_code = Some(code),
                }
            }
        }
        if let Some(code) = exited_code
        {
            self.game_running = false;
            self.log_receiver = None;
            Self::push_log(&mut self.logs, format!("[LAUNCHER] S4_Main.exe exited with code {code}"));
        }

        let prev_settings = self.launcher_settings.clone();
        self.draw_top_panel(ui);
        self.draw_bottom_panel(ui);
        self.draw_main_panel(ui);
        if self.launcher_settings != prev_settings
        {
            self.save_config();
        }
    }
}

fn main()
{
    std::panic::set_hook(Box::new(|info|
    {
        unsafe
        {
            let message = match info.payload_as_str()
            {
                Some(payload) => { payload }
                None => { "Failed to even retrieve the error message? Something is really fucked up :(" }
            };

            let caption = "Error has occured in the launcher";
            let message_wide: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
            let caption_wide: Vec<u16> = caption.encode_utf16().chain(std::iter::once(0)).collect();
            MessageBoxW(None, PCWSTR(message_wide.as_ptr()), PCWSTR(caption_wide.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }));

    let app_icon = std::sync::Arc::new(egui::IconData {
        rgba: include_bytes!("../../images/goldvein_icon_32x32.rgba").to_vec(),
        width: 32,
        height: 32,
    });

    let mut native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([700.0, 500.0])
            .with_min_inner_size([700.0, 500.0])
            .with_icon(app_icon),
        centered: true,
        ..Default::default()
    };
    native_options.glow_options.vsync = false;

    eframe::run_native(
        "GoldVein Launcher",
        native_options,
        Box::new(|cc| Ok(Box::new(LauncherGui::new(cc)))),
    ).unwrap();
}