use windows::{
    Win32::{
        Foundation::{HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
                D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_SRV_DIMENSION_TEXTURE2D,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
                D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_WRITE_DISCARD,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
                D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11CreateDeviceAndSwapChain, ID3D11Buffer,
                ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
                ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
            },
            Dxgi::{
                Common::{
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16_UINT, DXGI_RATIONAL,
                    DXGI_SAMPLE_DESC,
                },
                DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT,
                DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_DISCARD,
                DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter,
                IDXGIDevice, IDXGIFactory, IDXGISwapChain,
            },
            Gdi::{
                GetDC, GetDeviceCaps, GetMonitorInfoA, LOGPIXELSX, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromWindow, ReleaseDC,
            },
        },
        System::LibraryLoader::{GetModuleHandleA, GetProcAddress},
        UI::WindowsAndMessaging::GetClientRect,
    },
    core::{BOOL, Interface, s},
};

const DEFAULT_WINDOW_WIDTH: i32 = 800;
const DEFAULT_WINDOW_HEIGHT: i32 = 600;

// Precompiled shader bytecode generated from shaders/presenter.hlsl so we never depend on d3dcompiler_47 at runtime.
const VERTEX_SHADER_BYTECODE: &[u8] = include_bytes!("../shaders/vertex_shader.cso");
const PIXEL_SHADER_BYTECODE: &[u8] = include_bytes!("../shaders/pixel_shader.cso");

#[repr(C)]
struct ShaderConstants {
    source_width: u32,
    source_height: u32,
    is_rgb565: u32,
    padding: u32,
}

pub struct Direct3D11Presenter {
    window_handle: HWND,
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain,
    render_target_view: Option<ID3D11RenderTargetView>,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    constant_buffer: ID3D11Buffer,
    source_texture: Option<ID3D11Texture2D>,
    source_shader_resource_view: Option<ID3D11ShaderResourceView>,
    source_width: u32,
    source_height: u32,
    swap_chain_width: u32,
    swap_chain_height: u32,
    last_logged_source_width: u32,
    last_logged_source_height: u32,
    last_logged_viewport: (i32, i32, i32, i32),
}

unsafe fn query_window_dpi_and_monitor(window_handle: HWND) -> (u32, i32, i32) {
    let mut dpi: u32 = 0;
    if let Ok(user32) = unsafe { GetModuleHandleA(s!("user32.dll")) } {
        if let Some(symbol) = unsafe { GetProcAddress(user32, s!("GetDpiForWindow")) } {
            type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
            let get_dpi_for_window: GetDpiForWindowFn = unsafe { std::mem::transmute(symbol) };
            dpi = unsafe { get_dpi_for_window(window_handle) };
        }
    }
    if dpi == 0 {
        let hdc = unsafe { GetDC(Some(window_handle)) };
        if !hdc.is_invalid() {
            dpi = unsafe { GetDeviceCaps(Some(hdc), LOGPIXELSX) }.max(0) as u32;
            let _ = unsafe { ReleaseDC(Some(window_handle), hdc) };
        }
    }

    let mut monitor_width = 0;
    let mut monitor_height = 0;
    let monitor = unsafe { MonitorFromWindow(window_handle, MONITOR_DEFAULTTONEAREST) };
    if !monitor.is_invalid() {
        let mut monitor_info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoA(monitor, &mut monitor_info) }.as_bool() {
            monitor_width = monitor_info.rcMonitor.right - monitor_info.rcMonitor.left;
            monitor_height = monitor_info.rcMonitor.bottom - monitor_info.rcMonitor.top;
        }
    }

    return (dpi, monitor_width, monitor_height);
}

unsafe impl Send for Direct3D11Presenter {}

impl Direct3D11Presenter {
    pub unsafe fn create(window_handle: HWND) -> Option<Self> {
        let mut client_rectangle = RECT {
            left: 0,
            top: 0,
            right: DEFAULT_WINDOW_WIDTH,
            bottom: DEFAULT_WINDOW_HEIGHT,
        };
        let _ = unsafe { GetClientRect(window_handle, &mut client_rectangle) };
        let initial_width = (client_rectangle.right - client_rectangle.left).max(1) as u32;
        let initial_height = (client_rectangle.bottom - client_rectangle.top).max(1) as u32;
        let (dpi, monitor_width, monitor_height) =
            unsafe { query_window_dpi_and_monitor(window_handle) };
        println!(
            "[Direct3D11] Creating SwapChain: client={}x{}, window_dpi={} ({}%), monitor={}x{}",
            initial_width,
            initial_height,
            dpi,
            (dpi * 100) / 96,
            monitor_width,
            monitor_height,
        );

        let feature_levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut swap_chain: Option<IDXGISwapChain> = None;
        let mut device: Option<ID3D11Device> = None;
        let mut device_context: Option<ID3D11DeviceContext> = None;

        let attempts = [
            (
                D3D_DRIVER_TYPE_HARDWARE,
                "HARDWARE",
                2u32,
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                "FLIP_DISCARD",
                "primary GPU with Win10+ flip presentation",
            ),
            (
                D3D_DRIVER_TYPE_HARDWARE,
                "HARDWARE",
                1u32,
                DXGI_SWAP_EFFECT_DISCARD,
                "DISCARD",
                "GPU fallback when FLIP_DISCARD is unsupported (e.g. Win7/8/Wine)",
            ),
            (
                D3D_DRIVER_TYPE_WARP,
                "WARP",
                2u32,
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                "FLIP_DISCARD",
                "CPU software rasterizer fallback because all HARDWARE attempts failed",
            ),
            (
                D3D_DRIVER_TYPE_WARP,
                "WARP",
                1u32,
                DXGI_SWAP_EFFECT_DISCARD,
                "DISCARD",
                "CPU software rasterizer + legacy DISCARD fallback when FLIP_DISCARD fails on WARP",
            ),
        ];
        let mut chosen_driver = "";
        let mut chosen_swap_effect = "";
        let mut chosen_feature_level = D3D_FEATURE_LEVEL_10_0;
        let mut last_error = None;
        let mut logged_warp_transition = false;

        for (driver_type, driver_label, buffer_count, swap_effect, swap_label, reason) in attempts {
            if driver_type == D3D_DRIVER_TYPE_WARP && !logged_warp_transition {
                logged_warp_transition = true;
                println!(
                    "[Direct3D11] All HARDWARE device creation attempts failed (e.g. VM without 3D accel, missing/basic GPU driver, RDP, or pre-DX10 GPU). falling back to D3D_DRIVER_TYPE_WARP (CPU software rasterizer)"
                );
            }

            println!(
                "[Direct3D11] Trying D3D11CreateDeviceAndSwapChain: driver={driver_label}, swap_effect={swap_label}, buffers={buffer_count} ({reason})"
            );

            let mut description = DXGI_SWAP_CHAIN_DESC::default();
            description.BufferDesc.Width = initial_width;
            description.BufferDesc.Height = initial_height;
            description.BufferDesc.RefreshRate = DXGI_RATIONAL {
                Numerator: 0,
                Denominator: 1,
            };
            description.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            description.SampleDesc = DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            };
            description.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
            description.BufferCount = buffer_count;
            description.OutputWindow = window_handle;
            description.Windowed = BOOL(1);
            description.SwapEffect = swap_effect;

            swap_chain = None;
            device = None;
            device_context = None;

            match unsafe {
                D3D11CreateDeviceAndSwapChain(
                    None,
                    driver_type,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&description),
                    Some(&mut swap_chain),
                    Some(&mut device),
                    Some(&mut chosen_feature_level),
                    Some(&mut device_context),
                )
            } {
                Ok(()) => {
                    chosen_driver = driver_label;
                    chosen_swap_effect = swap_label;
                    break;
                }
                Err(error) => {
                    println!(
                        "[Direct3D11] D3D11CreateDeviceAndSwapChain failed (driver={driver_label}, swap_effect={swap_label}, buffers={buffer_count}): {error}"
                    );
                    last_error = Some(error);
                }
            }
        }

        let (Some(swap_chain), Some(device), Some(device_context)) =
            (swap_chain, device, device_context)
        else {
            if let Some(error) = last_error {
                println!(
                    "[Direct3D11] All HARDWARE and WARP D3D11CreateDeviceAndSwapChain attempts failed (check D3D11 runtime / d3d10warp.dll / feature level >= 10_0). Last error: {error}"
                );
            }
            return None;
        };

        println!(
            "[Direct3D11] Device created: driver={}, feature_level={:#X}, swap_effect={}",
            chosen_driver, chosen_feature_level.0, chosen_swap_effect
        );
        if chosen_driver == "WARP" {
            println!("[Direct3D11] Running on WARP CPU software rasterizer");
        }

        match device.cast::<IDXGIDevice>() {
            Ok(dxgi_device) => match unsafe { dxgi_device.GetParent::<IDXGIAdapter>() } {
                Ok(dxgi_adapter) => {
                    match unsafe { dxgi_adapter.GetDesc() } {
                        Ok(adapter_desc) => {
                            let end = adapter_desc
                                .Description
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(adapter_desc.Description.len());
                            let gpu_name =
                                String::from_utf16_lossy(&adapter_desc.Description[..end]);
                            println!(
                                "[Direct3D11] GPU Adapter: \"{}\" (Vendor={:#06X}, Device={:#06X}, VRAM={} MB, Shared={} MB)",
                                gpu_name,
                                adapter_desc.VendorId,
                                adapter_desc.DeviceId,
                                adapter_desc.DedicatedVideoMemory / (1024 * 1024),
                                adapter_desc.SharedSystemMemory / (1024 * 1024),
                            );
                        }
                        Err(error) => println!(
                            "[Direct3D11] IDXGIAdapter::GetDesc failed (adapter metadata unavailable): {error}"
                        ),
                    }
                    match unsafe { dxgi_adapter.GetParent::<IDXGIFactory>() } {
                        Ok(dxgi_factory) => {
                            if let Err(error) = unsafe {
                                dxgi_factory.MakeWindowAssociation(
                                    window_handle,
                                    DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER,
                                )
                            } {
                                println!(
                                    "[Direct3D11] MakeWindowAssociation(NO_WINDOW_CHANGES | NO_ALT_ENTER) failed (DXGI may intercept Alt+Enter): {error}"
                                );
                            }
                        }
                        Err(error) => println!(
                            "[Direct3D11] IDXGIAdapter::GetParent(IDXGIFactory) failed: {error}"
                        ),
                    }
                }
                Err(error) => {
                    println!("[Direct3D11] IDXGIDevice::GetParent(IDXGIAdapter) failed: {error}")
                }
            },
            Err(error) => {
                println!("[Direct3D11] ID3D11Device::cast::<IDXGIDevice>() failed: {error}")
            }
        }

        let mut vertex_shader: Option<ID3D11VertexShader> = None;
        let mut pixel_shader: Option<ID3D11PixelShader> = None;
        if let Err(error) = unsafe {
            device.CreateVertexShader(VERTEX_SHADER_BYTECODE, None, Some(&mut vertex_shader))
        } {
            println!("[Direct3D11] CreateVertexShader failed: {error}");
            return None;
        }
        if let Err(error) = unsafe {
            device.CreatePixelShader(PIXEL_SHADER_BYTECODE, None, Some(&mut pixel_shader))
        } {
            println!("[Direct3D11] CreatePixelShader failed: {error}");
            return None;
        }

        let constant_buffer_description = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<ShaderConstants>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut constant_buffer: Option<ID3D11Buffer> = None;
        if let Err(error) = unsafe {
            device.CreateBuffer(
                &constant_buffer_description,
                None,
                Some(&mut constant_buffer),
            )
        } {
            println!("[Direct3D11] CreateBuffer(ShaderConstants) failed: {error}");
            return None;
        }

        let mut presenter = Self {
            window_handle,
            device,
            device_context,
            swap_chain,
            render_target_view: None,
            vertex_shader: vertex_shader?,
            pixel_shader: pixel_shader?,
            constant_buffer: constant_buffer?,
            source_texture: None,
            source_shader_resource_view: None,
            source_width: 0,
            source_height: 0,
            swap_chain_width: initial_width,
            swap_chain_height: initial_height,
            last_logged_source_width: 0,
            last_logged_source_height: 0,
            last_logged_viewport: (0, 0, 0, 0),
        };

        if !unsafe { presenter.create_backbuffer_view() } {
            return None;
        }

        return Some(presenter);
    }

    unsafe fn create_backbuffer_view(&mut self) -> bool {
        self.render_target_view = None;
        let backbuffer = match unsafe { self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) } {
            Ok(bb) => bb,
            Err(error) => {
                println!("[Direct3D11] swap_chain.GetBuffer(0) failed: {error}");
                return false;
            }
        };

        let mut render_target_view: Option<ID3D11RenderTargetView> = None;
        if let Err(error) = unsafe {
            self.device
                .CreateRenderTargetView(&backbuffer, None, Some(&mut render_target_view))
        } {
            println!("[Direct3D11] CreateRenderTargetView failed: {error}");
            return false;
        }
        return self.render_target_view_set(render_target_view);
    }

    fn render_target_view_set(&mut self, view: Option<ID3D11RenderTargetView>) -> bool {
        self.render_target_view = view;
        return self.render_target_view.is_some();
    }

    unsafe fn ensure_source_texture(&mut self, width: u32, height: u32) -> bool {
        if self.source_width == width
            && self.source_height == height
            && self.source_texture.is_some()
        {
            return true;
        }

        self.source_shader_resource_view = None;
        self.source_texture = None;

        let mut texture_description = D3D11_TEXTURE2D_DESC::default();
        texture_description.Width = width;
        texture_description.Height = height;
        texture_description.MipLevels = 1;
        texture_description.ArraySize = 1;
        texture_description.Format = DXGI_FORMAT_R16_UINT;
        texture_description.SampleDesc = DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        };
        texture_description.Usage = D3D11_USAGE_DYNAMIC;
        texture_description.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        texture_description.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE.0 as u32;

        let mut source_texture: Option<ID3D11Texture2D> = None;
        if let Err(error) = unsafe {
            self.device
                .CreateTexture2D(&texture_description, None, Some(&mut source_texture))
        } {
            println!("[Direct3D11] CreateTexture2D({width}x{height}, R16_UINT) failed: {error}");
            return false;
        }
        let Some(texture) = source_texture else {
            return false;
        };

        let view_description = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16_UINT,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut source_view: Option<ID3D11ShaderResourceView> = None;
        if let Err(error) = unsafe {
            self.device.CreateShaderResourceView(
                &texture,
                Some(&view_description),
                Some(&mut source_view),
            )
        } {
            println!("[Direct3D11] CreateShaderResourceView({width}x{height}) failed: {error}");
            return false;
        }
        if source_view.is_none() {
            println!("[Direct3D11] CreateShaderResourceView({width}x{height}) returned None");
            return false;
        }

        self.source_texture = Some(texture);
        self.source_shader_resource_view = source_view;
        self.source_width = width;
        self.source_height = height;
        return true;
    }

    pub fn swap_chain_dimensions(&self) -> (u32, u32) {
        return (self.swap_chain_width, self.swap_chain_height);
    }

    pub unsafe fn set_fullscreen_state(&mut self, fullscreen_enabled: bool) -> bool {
        if let Err(error) = unsafe { self.swap_chain.SetFullscreenState(fullscreen_enabled, None) }
        {
            println!("[Direct3D11] SetFullscreenState({fullscreen_enabled}) failed: {error}");
            return false;
        }
        return true;
    }

    pub unsafe fn sync_swap_chain_size(&mut self, force_resize: bool) -> bool {
        let mut client_rectangle = RECT::default();
        let _ = unsafe { GetClientRect(self.window_handle, &mut client_rectangle) };
        let client_width = (client_rectangle.right - client_rectangle.left).max(1) as u32;
        let client_height = (client_rectangle.bottom - client_rectangle.top).max(1) as u32;

        if force_resize
            || client_width != self.swap_chain_width
            || client_height != self.swap_chain_height
        {
            // Drop the old render target view first or DXGI refuses to resize the backbuffer.
            self.render_target_view = None;
            if let Err(error) = unsafe {
                self.swap_chain.ResizeBuffers(
                    0,
                    client_width,
                    client_height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
            } {
                println!(
                    "[Direct3D11] swap_chain.ResizeBuffers({client_width}x{client_height}) failed: {error}"
                );
                return false;
            }
            self.swap_chain_width = client_width;
            self.swap_chain_height = client_height;
            let (dpi, monitor_width, monitor_height) =
                unsafe { query_window_dpi_and_monitor(self.window_handle) };
            println!(
                "[Direct3D11] SwapChain resized: {}x{} (force={}, dpi={} [{}%], monitor={}x{})",
                client_width,
                client_height,
                force_resize,
                dpi,
                (dpi * 100) / 96,
                monitor_width,
                monitor_height,
            );
            return unsafe { self.create_backbuffer_view() };
        }

        return true;
    }

    pub unsafe fn present_pixels(
        &mut self,
        source_pixels: *const u16,
        source_pitch_bytes: u32,
        width: u32,
        height: u32,
        is_rgb565: bool,
        viewport_rectangle: (i32, i32, i32, i32),
    ) -> bool {
        if !unsafe { self.sync_swap_chain_size(false) } {
            return false;
        }
        if !unsafe { self.ensure_source_texture(width, height) } {
            return false;
        }

        let Some(source_texture) = self.source_texture.as_ref() else {
            return false;
        };
        let Some(render_target_view) = self.render_target_view.clone() else {
            return false;
        };

        let mut mapped_texture = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(error) = unsafe {
            self.device_context.Map(
                source_texture,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped_texture),
            )
        } {
            println!("[Direct3D11] Map(source_texture, {width}x{height}) failed: {error}");
            return false;
        }
        // Copy row by row because the game surface and the GPU texture can pad each scanline to different pitches.
        let copy_row_bytes = (width as usize * 2)
            .min(source_pitch_bytes as usize)
            .min(mapped_texture.RowPitch as usize);
        let source_bytes = source_pixels as *const u8;
        let destination_bytes = mapped_texture.pData as *mut u8;
        for row in 0..height as usize {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source_bytes.add(row * source_pitch_bytes as usize),
                    destination_bytes.add(row * mapped_texture.RowPitch as usize),
                    copy_row_bytes,
                );
            }
        }
        unsafe { self.device_context.Unmap(source_texture, 0) };

        let mut mapped_constants = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe {
            self.device_context.Map(
                &self.constant_buffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped_constants),
            )
        }
        .is_ok()
        {
            let constants = ShaderConstants {
                source_width: width,
                source_height: height,
                is_rgb565: if is_rgb565 { 1 } else { 0 },
                padding: 0,
            };
            unsafe { std::ptr::write(mapped_constants.pData as *mut ShaderConstants, constants) };
            unsafe { self.device_context.Unmap(&self.constant_buffer, 0) };
        }

        if self.last_logged_source_width != width
            || self.last_logged_source_height != height
            || self.last_logged_viewport != viewport_rectangle
        {
            self.last_logged_source_width = width;
            self.last_logged_source_height = height;
            self.last_logged_viewport = viewport_rectangle;
            println!(
                "[Direct3D11] Present geometry: source={}x{} -> viewport={}x{} at ({}, {}), swapchain={}x{}",
                width,
                height,
                viewport_rectangle.2,
                viewport_rectangle.3,
                viewport_rectangle.0,
                viewport_rectangle.1,
                self.swap_chain_width,
                self.swap_chain_height,
            );
        }

        let black = [0.0f32, 0.0f32, 0.0f32, 1.0f32];
        let viewport = D3D11_VIEWPORT {
            TopLeftX: viewport_rectangle.0 as f32,
            TopLeftY: viewport_rectangle.1 as f32,
            Width: viewport_rectangle.2.max(1) as f32,
            Height: viewport_rectangle.3.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let render_targets = [Some(render_target_view.clone())];
        let shader_resources = [self.source_shader_resource_view.clone()];
        let constant_buffers = [Some(self.constant_buffer.clone())];

        unsafe {
            // Clear to black for pillarbox or letterbox bars, and rebind the render target every frame since Flip model clears it after Present.
            self.device_context
                .ClearRenderTargetView(&render_target_view, &black);
            self.device_context
                .OMSetRenderTargets(Some(&render_targets), None);
            self.device_context.RSSetViewports(Some(&[viewport]));
            self.device_context.IASetInputLayout(None);
            self.device_context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.device_context.VSSetShader(&self.vertex_shader, None);
            self.device_context.PSSetShader(&self.pixel_shader, None);
            self.device_context
                .PSSetShaderResources(0, Some(&shader_resources));
            self.device_context
                .PSSetConstantBuffers(0, Some(&constant_buffers));
            self.device_context.Draw(3, 0);
        }

        if let Err(error) = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) }.ok() {
            let removed_reason = unsafe { self.device.GetDeviceRemovedReason() };
            println!(
                "[Direct3D11] swap_chain.Present failed: {error} (GetDeviceRemovedReason={removed_reason:?})"
            );
            return false;
        }
        return true;
    }
}

impl Drop for Direct3D11Presenter {
    fn drop(&mut self) {
        let _ = unsafe { self.swap_chain.SetFullscreenState(false, None) };
    }
}
