use std::{ffi::c_void, mem::ManuallyDrop, ptr, time::Instant};
use stream_codec::{
    decode_frame_rgb10a2, encode_frame_rgb10a2, evaluate_blocks, slice_geometries, vectors, Rgb10,
    BLOCK_PIXELS, BLOCK_WORDS,
};
use windows::{
    core::{s, Interface, Result},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D::{Fxc::*, *},
            Direct3D12::*,
            Dxgi::{Common::*, *},
        },
        System::Threading::*,
    },
};

const HLSL_SOURCE: &str = include_str!("shaders/codec_12bpp_v1.hlsl");
const YUV10_HLSL_SOURCE: &str = include_str!("shaders/yuv10_to_rgb10.hlsl");

pub(crate) unsafe fn create_decode_pipeline(
    device: &ID3D12Device,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    unsafe {
        create_compute_pipeline_from_hlsl(
            device,
            HLSL_SOURCE,
            s!("codec_12bpp_v1.hlsl"),
            s!("cs_decode_12bpp_v1"),
        )
    }
}

pub(crate) unsafe fn create_yuv10_pipeline(
    device: &ID3D12Device,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    unsafe {
        create_compute_pipeline_from_hlsl(
            device,
            YUV10_HLSL_SOURCE,
            s!("yuv10_to_rgb10.hlsl"),
            s!("cs_yuv10_to_rgb10"),
        )
    }
}

unsafe fn create_compute_pipeline_from_hlsl(
    device: &ID3D12Device,
    source: &str,
    source_name: windows::core::PCSTR,
    entry_point: windows::core::PCSTR,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    unsafe {
        let mut shader_blob: Option<ID3DBlob> = None;
        let mut err_blob: Option<ID3DBlob> = None;
        let compile_res = D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            source_name,
            None,
            None,
            entry_point,
            s!("cs_5_1"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut shader_blob,
            Some(&mut err_blob),
        );
        if let Err(err) = compile_res {
            if let Some(eb) = err_blob {
                let msg = std::slice::from_raw_parts(
                    eb.GetBufferPointer().cast::<u8>(),
                    eb.GetBufferSize(),
                );
                eprintln!("HLSL compile error: {}", String::from_utf8_lossy(msg));
            }
            return Err(err);
        }
        let shader_blob = shader_blob.unwrap();

        let uav_range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 5,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &uav_range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let mut rs_blob: Option<ID3DBlob> = None;
        let mut rs_err: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(
            &rs_desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut rs_blob,
            Some(&mut rs_err),
        )?;
        let rs_blob = rs_blob.unwrap();
        let root_sig: ID3D12RootSignature = device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(
                rs_blob.GetBufferPointer().cast::<u8>(),
                rs_blob.GetBufferSize(),
            ),
        )?;

        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root_sig.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: shader_blob.GetBufferPointer(),
                BytecodeLength: shader_blob.GetBufferSize(),
            },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&pso_desc)?;
        let mut pso_desc = pso_desc;
        ManuallyDrop::drop(&mut pso_desc.pRootSignature);
        Ok((root_sig, pso))
    }
}

struct ComputeDevice {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    fence_value: u64,
    root_sig: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    uav_heap: ID3D12DescriptorHeap,
    query_heap: ID3D12QueryHeap,
    query_readback: ID3D12Resource,
    timestamp_freq: u64,
    adapter_name: String,
}

impl ComputeDevice {
    unsafe fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let adapter: IDXGIAdapter1 =
                factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
            let desc = adapter.GetDesc1()?;
            let adapter_name = String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_string();
            let mut device = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device: ID3D12Device = device.unwrap();

            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let timestamp_freq = queue.GetTimestampFrequency()?;
            let allocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;

            // Compile HLSL compute shader.
            let mut shader_blob: Option<ID3DBlob> = None;
            let mut err_blob: Option<ID3DBlob> = None;
            let compile_res = D3DCompile(
                HLSL_SOURCE.as_ptr().cast(),
                HLSL_SOURCE.len(),
                s!("codec_12bpp_v1.hlsl"),
                None,
                None,
                s!("cs_decode_12bpp_v1"),
                s!("cs_5_1"),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut shader_blob,
                Some(&mut err_blob),
            );
            if let Err(err) = compile_res {
                if let Some(eb) = err_blob {
                    let msg = std::slice::from_raw_parts(
                        eb.GetBufferPointer().cast::<u8>(),
                        eb.GetBufferSize(),
                    );
                    eprintln!("HLSL compile error: {}", String::from_utf8_lossy(msg));
                }
                return Err(err);
            }
            let shader_blob = shader_blob.unwrap();

            // Root signature:
            // [0] 5x 32-bit root constants at b0
            // [1] Root SRV at t0 (StructuredBuffer<uint> compressed blocks)
            // [2] Descriptor table with 1 UAV at u0 (RWTexture2D<unorm float4> output)
            let uav_range = D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: 1,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            };
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: 5,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: 1,
                            pDescriptorRanges: &uav_range,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            let mut rs_blob: Option<ID3DBlob> = None;
            let mut rs_err: Option<ID3DBlob> = None;
            D3D12SerializeRootSignature(
                &rs_desc,
                D3D_ROOT_SIGNATURE_VERSION_1,
                &mut rs_blob,
                Some(&mut rs_err),
            )?;
            let rs_blob = rs_blob.unwrap();
            let root_sig: ID3D12RootSignature = device.CreateRootSignature(
                0,
                std::slice::from_raw_parts(
                    rs_blob.GetBufferPointer().cast::<u8>(),
                    rs_blob.GetBufferSize(),
                ),
            )?;

            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root_sig.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: shader_blob.GetBufferPointer(),
                    BytecodeLength: shader_blob.GetBufferSize(),
                },
                ..Default::default()
            };
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&pso_desc)?;
            let mut pso_desc = pso_desc;
            ManuallyDrop::drop(&mut pso_desc.pRootSignature);

            let uav_heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;

            let mut query_heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 4,
                    NodeMask: 0,
                },
                &mut query_heap,
            )?;
            let query_heap = query_heap.unwrap();
            let query_readback = create_buffer(
                &device,
                D3D12_HEAP_TYPE_READBACK,
                32,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;

            Ok(Self {
                device,
                queue,
                allocator,
                list,
                fence,
                event,
                fence_value: 0,
                root_sig,
                pso,
                uav_heap,
                query_heap,
                query_readback,
                timestamp_freq,
                adapter_name,
            })
        }
    }

    unsafe fn wait(&mut self) -> Result<()> {
        self.fence_value += 1;
        unsafe {
            self.queue.Signal(&self.fence, self.fence_value)?;
            if self.fence.GetCompletedValue() < self.fence_value {
                self.fence
                    .SetEventOnCompletion(self.fence_value, self.event)?;
                if WaitForSingleObject(self.event, 5000) != WAIT_OBJECT_0 {
                    return Err(windows::core::Error::new(E_FAIL, "GPU fence timed out"));
                }
            }
        }
        Ok(())
    }

    unsafe fn read_timestamps(&self, count: usize) -> Result<[u64; 4]> {
        unsafe {
            let mut ptr: *mut c_void = ptr::null_mut();
            self.query_readback.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: count * 8,
                }),
                Some(&mut ptr),
            )?;
            let slice = std::slice::from_raw_parts(ptr.cast::<u64>(), 4);
            let mut out = [0u64; 4];
            out[..count].copy_from_slice(&slice[..count]);
            self.query_readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(out)
        }
    }
}

impl Drop for ComputeDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = self.wait();
            let _ = CloseHandle(self.event);
        }
    }
}

unsafe fn create_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size_bytes: u64,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let mut resource: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: heap_type,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size_bytes.max(256),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            initial_state,
            None,
            &mut resource,
        )?;
    }
    Ok(resource.unwrap())
}

unsafe fn create_output_texture(
    device: &ID3D12Device,
    width: u32,
    height: u32,
) -> Result<ID3D12Resource> {
    let mut resource: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut resource,
        )?;
    }
    Ok(resource.unwrap())
}

unsafe fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let mut barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    };
    unsafe {
        list.ResourceBarrier(std::slice::from_ref(&barrier));
        ManuallyDrop::drop(&mut (*barrier.Anonymous.Transition).pResource);
    }
}

unsafe fn write_upload_u32(upload: &ID3D12Resource, words: &[u32]) -> Result<()> {
    unsafe {
        let mut ptr: *mut c_void = ptr::null_mut();
        upload.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr))?;
        let dst = std::slice::from_raw_parts_mut(ptr.cast::<u32>(), words.len());
        dst.copy_from_slice(words);
        upload.Unmap(0, None);
    }
    Ok(())
}

unsafe fn readback_texture_rgb10a2(
    gpu: &mut ComputeDevice,
    texture: &ID3D12Resource,
    width: u32,
    height: u32,
) -> Result<Vec<u32>> {
    let row_pitch = (width as usize * 4).div_ceil(256) * 256;
    let total_bytes = row_pitch * height as usize;
    unsafe {
        let readback = create_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_READBACK,
            total_bytes as u64,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        gpu.allocator.Reset()?;
        gpu.list.Reset(&gpu.allocator, None)?;
        transition(
            &gpu.list,
            texture,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        let mut src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            ..Default::default()
        };
        let mut dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(readback.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: row_pitch as u32,
                    },
                },
            },
        };
        gpu.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        ManuallyDrop::drop(&mut dst.pResource);
        ManuallyDrop::drop(&mut src.pResource);
        transition(
            &gpu.list,
            texture,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        gpu.list.Close()?;
        gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
        gpu.wait()?;

        let mut ptr: *mut c_void = ptr::null_mut();
        readback.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: total_bytes,
            }),
            Some(&mut ptr),
        )?;
        let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), total_bytes);
        let mut out = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height as usize {
            let row = &raw[y * row_pitch..y * row_pitch + width as usize * 4];
            for px in row.as_chunks::<4>().0 {
                out.push(u32::from_le_bytes(*px));
            }
        }
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        Ok(out)
    }
}

unsafe fn bind_output_uav(gpu: &ComputeDevice, texture: &ID3D12Resource) {
    let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R10G10B10A2_UNORM,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    unsafe {
        gpu.device.CreateUnorderedAccessView(
            texture,
            None,
            Some(&uav_desc),
            gpu.uav_heap.GetCPUDescriptorHandleForHeapStart(),
        );
    }
}

unsafe fn dispatch_slice(
    gpu: &ComputeDevice,
    srv_gpu_addr: u64,
    width: u32,
    row_start: u32,
    row_count: u32,
    block_base: u32,
) {
    let blocks_per_row = width / BLOCK_PIXELS as u32;
    let constants = [width, blocks_per_row, row_start, row_count, block_base];
    unsafe {
        gpu.list.SetComputeRootSignature(&gpu.root_sig);
        gpu.list.SetPipelineState(&gpu.pso);
        gpu.list.SetDescriptorHeaps(&[Some(gpu.uav_heap.clone())]);
        gpu.list
            .SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
        gpu.list.SetComputeRootShaderResourceView(1, srv_gpu_addr);
        gpu.list
            .SetComputeRootDescriptorTable(2, gpu.uav_heap.GetGPUDescriptorHandleForHeapStart());
        gpu.list
            .Dispatch(blocks_per_row.div_ceil(32), row_count.div_ceil(4), 1);
    }
}

fn stats_us(mut values: Vec<f64>) -> serde_json::Value {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let p = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({
        "n": values.len(),
        "min_us": p(0.0),
        "p50_us": p(0.5),
        "p95_us": p(0.95),
        "p99_us": p(0.99),
        "max_us": p(1.0),
    })
}

fn diff_rgb10a2(expected: &[u32], actual: &[u32]) -> (usize, Option<serde_json::Value>) {
    let mut mismatches = 0usize;
    let mut first = None;
    for (idx, (&e, &a)) in expected.iter().zip(actual.iter()).enumerate() {
        if e != a {
            mismatches += 1;
            if first.is_none() {
                first = Some(serde_json::json!({
                    "pixel_index": idx,
                    "expected_hex": format!("0x{e:08x}"),
                    "actual_hex": format!("0x{a:08x}"),
                }));
            }
        }
    }
    (mismatches, first)
}

pub fn run_verify() -> std::result::Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let mut gpu = ComputeDevice::new()?;
        let freq_us = gpu.timestamp_freq as f64 / 1e6;

        // 1. Golden vectors 0-bit parity check.
        let mut golden = vectors::golden_blocks();
        let blocks_per_row = 16u32;
        while !golden.len().is_multiple_of(blocks_per_row as usize) {
            golden.push(golden[0]);
        }
        let g_width = blocks_per_row * BLOCK_PIXELS as u32;
        let g_height = (golden.len() / blocks_per_row as usize) as u32;
        let mut g_pixels = Vec::with_capacity(golden.len() * BLOCK_PIXELS);
        for blk in &golden {
            for p in blk {
                g_pixels.push(p.pack_rgb10a2());
            }
        }
        let g_encoded = encode_frame_rgb10a2(g_width, g_height, &g_pixels).unwrap();
        let g_cpu_decoded = decode_frame_rgb10a2(g_width, g_height, &g_encoded).unwrap();

        let g_upload = create_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_UPLOAD,
            (g_encoded.len() * 4) as u64,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        write_upload_u32(&g_upload, &g_encoded)?;
        let g_tex = create_output_texture(&gpu.device, g_width, g_height)?;
        bind_output_uav(&gpu, &g_tex);

        gpu.allocator.Reset()?;
        gpu.list.Reset(&gpu.allocator, None)?;
        dispatch_slice(
            &gpu,
            g_upload.GetGPUVirtualAddress(),
            g_width,
            0,
            g_height,
            0,
        );
        gpu.list.Close()?;
        gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
        gpu.wait()?;

        let g_gpu_decoded = readback_texture_rgb10a2(&mut gpu, &g_tex, g_width, g_height)?;
        let (golden_mismatches, golden_first_diff) = diff_rgb10a2(&g_cpu_decoded, &g_gpu_decoded);

        // 2. 4K (3840x2160) full-frame 0-bit parity + partial slice update + GPU timing benchmark.
        let width = 3840u32;
        let height = 2160u32;
        let frame_a = vectors::generate_test_frame_rgb10a2(width, height);
        let encoded_a = encode_frame_rgb10a2(width, height, &frame_a).unwrap();
        let cpu_decoded_a = decode_frame_rgb10a2(width, height, &encoded_a).unwrap();

        let bytes_4k = (encoded_a.len() * 4) as u64;
        let upload_4k = create_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_UPLOAD,
            bytes_4k,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let default_4k = create_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_DEFAULT,
            bytes_4k,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        write_upload_u32(&upload_4k, &encoded_a)?;

        let tex_4k = create_output_texture(&gpu.device, width, height)?;
        bind_output_uav(&gpu, &tex_4k);

        // Copy once to Default heap and decode full 4K frame.
        gpu.allocator.Reset()?;
        gpu.list.Reset(&gpu.allocator, None)?;
        gpu.list
            .CopyBufferRegion(&default_4k, 0, &upload_4k, 0, bytes_4k);
        transition(
            &gpu.list,
            &default_4k,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        dispatch_slice(&gpu, default_4k.GetGPUVirtualAddress(), width, 0, height, 0);
        gpu.list.Close()?;
        gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
        gpu.wait()?;

        let gpu_decoded_4k = readback_texture_rgb10a2(&mut gpu, &tex_4k, width, height)?;
        let (frame4k_mismatches, frame4k_first_diff) =
            diff_rgb10a2(&cpu_decoded_a, &gpu_decoded_4k);

        // 3. Partial slice update verification: overwrite ONLY even slices with Frame B.
        let slices = slice_geometries(width, height, 32).unwrap();
        let solid_b = Rgb10::new(911, 222, 777).pack_rgb10a2();
        let frame_b = vec![solid_b; width as usize * height as usize];
        let encoded_b = encode_frame_rgb10a2(width, height, &frame_b).unwrap();
        let upload_b = create_buffer(
            &gpu.device,
            D3D12_HEAP_TYPE_UPLOAD,
            bytes_4k,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        write_upload_u32(&upload_b, &encoded_b)?;

        gpu.allocator.Reset()?;
        gpu.list.Reset(&gpu.allocator, None)?;
        for s in slices.iter().filter(|s| s.slice_id % 2 == 0) {
            dispatch_slice(
                &gpu,
                upload_b.GetGPUVirtualAddress(),
                width,
                s.row_start,
                s.row_count,
                s.block_offset as u32,
            );
        }
        gpu.list.Close()?;
        gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
        gpu.wait()?;

        let partial_actual = readback_texture_rgb10a2(&mut gpu, &tex_4k, width, height)?;
        let mut partial_mismatches = 0usize;
        for s in &slices {
            let start_px = s.row_start as usize * width as usize;
            let end_px = (s.row_start + s.row_count) as usize * width as usize;
            if s.slice_id % 2 == 0 {
                for &px in &partial_actual[start_px..end_px] {
                    if px != solid_b {
                        partial_mismatches += 1;
                    }
                }
            } else {
                for (&e, &a) in cpu_decoded_a[start_px..end_px]
                    .iter()
                    .zip(&partial_actual[start_px..end_px])
                {
                    if e != a {
                        partial_mismatches += 1;
                    }
                }
            }
        }

        // 4. GPU Timestamp benchmarks at 4K (3840x2160): 20 warmup + 200 measured iterations.
        // Path A: Direct read from Upload Heap + 32-slice Compute Decode (zero intermediate copy).
        // Path B: CopyBufferRegion (Upload -> Default) + 32-slice Compute Decode.
        // Path C: Default Heap resident Compute Decode only (pure shader time).
        let warmup = 20usize;
        let iters = 200usize;
        let mut direct_upload_gpu_us = Vec::with_capacity(iters);
        let mut copy_plus_decode_gpu_us = Vec::with_capacity(iters);
        let mut pure_shader_gpu_us = Vec::with_capacity(iters);
        let mut pure_shader_single_gpu_us = Vec::with_capacity(iters);
        let mut cpu_upload_and_fence_us = Vec::with_capacity(iters);

        // Keep upload_4k persistently mapped for realistic streaming CPU memcpy + GPU timing.
        let mut mapped_ptr: *mut c_void = ptr::null_mut();
        upload_4k.Map(
            0,
            Some(&D3D12_RANGE { Begin: 0, End: 0 }),
            Some(&mut mapped_ptr),
        )?;
        let upload_slice =
            std::slice::from_raw_parts_mut(mapped_ptr.cast::<u32>(), encoded_a.len());

        // Path A: CPU memcpy + Direct Upload Heap SRV -> 32-slice Compute Decode.
        for iter in 0..(warmup + iters) {
            let t0 = Instant::now();
            upload_slice.copy_from_slice(&encoded_a);
            gpu.allocator.Reset()?;
            gpu.list.Reset(&gpu.allocator, None)?;
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for s in &slices {
                dispatch_slice(
                    &gpu,
                    upload_4k.GetGPUVirtualAddress(),
                    width,
                    s.row_start,
                    s.row_count,
                    s.block_offset as u32,
                );
            }
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            gpu.list.ResolveQueryData(
                &gpu.query_heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                2,
                &gpu.query_readback,
                0,
            );
            gpu.list.Close()?;
            gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
            gpu.wait()?;
            let wall_us = t0.elapsed().as_secs_f64() * 1e6;
            if iter >= warmup {
                let ts = gpu.read_timestamps(2)?;
                direct_upload_gpu_us.push((ts[1] - ts[0]) as f64 / freq_us);
                cpu_upload_and_fence_us.push(wall_us);
            }
        }
        upload_4k.Unmap(0, None);

        // Path B & C: CopyBufferRegion (Upload -> Default) + 32-slice Compute Decode (separate timestamps).
        for iter in 0..(warmup + iters) {
            gpu.allocator.Reset()?;
            gpu.list.Reset(&gpu.allocator, None)?;
            transition(
                &gpu.list,
                &default_4k,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            gpu.list
                .CopyBufferRegion(&default_4k, 0, &upload_4k, 0, bytes_4k);
            transition(
                &gpu.list,
                &default_4k,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            );
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            for s in &slices {
                dispatch_slice(
                    &gpu,
                    default_4k.GetGPUVirtualAddress(),
                    width,
                    s.row_start,
                    s.row_count,
                    s.block_offset as u32,
                );
            }
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            gpu.list.ResolveQueryData(
                &gpu.query_heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                3,
                &gpu.query_readback,
                0,
            );
            gpu.list.Close()?;
            gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
            gpu.wait()?;
            if iter >= warmup {
                let ts = gpu.read_timestamps(3)?;
                copy_plus_decode_gpu_us.push((ts[2] - ts[0]) as f64 / freq_us);
                pure_shader_gpu_us.push((ts[2] - ts[1]) as f64 / freq_us);
            }
        }

        // Path D: Default Heap single-dispatch full-frame Compute Decode.
        for iter in 0..(warmup + iters) {
            gpu.allocator.Reset()?;
            gpu.list.Reset(&gpu.allocator, None)?;
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            dispatch_slice(&gpu, default_4k.GetGPUVirtualAddress(), width, 0, height, 0);
            gpu.list
                .EndQuery(&gpu.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            gpu.list.ResolveQueryData(
                &gpu.query_heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                2,
                &gpu.query_readback,
                0,
            );
            gpu.list.Close()?;
            gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
            gpu.wait()?;
            if iter >= warmup {
                let ts = gpu.read_timestamps(2)?;
                pure_shader_single_gpu_us.push((ts[1] - ts[0]) as f64 / freq_us);
            }
        }

        // 5. Compute CPU Oracle quality statistics on golden vectors and 4K quadrants.
        let golden_stats = evaluate_blocks(&golden);
        let quadrant_stats =
            |name: &str, x0: u32, y0: u32, qw: u32, qh: u32| -> serde_json::Value {
                let mut blks = Vec::with_capacity((qw as usize / BLOCK_PIXELS) * qh as usize);
                for y in y0..(y0 + qh) {
                    let row_base = y as usize * width as usize + x0 as usize;
                    for chunk in frame_a[row_base..row_base + qw as usize]
                        .as_chunks::<BLOCK_PIXELS>()
                        .0
                    {
                        let mut b = [Rgb10::default(); BLOCK_PIXELS];
                        for (dst, &src) in b.iter_mut().zip(chunk) {
                            *dst = Rgb10::unpack_rgb10a2(src);
                        }
                        blks.push(b);
                    }
                }
                let st = evaluate_blocks(&blks);
                serde_json::json!({
                    "corpus": name,
                    "blocks": st.blocks,
                    "psnr_db": st.psnr_db(),
                    "max_channel_error_10bit": st.max_channel_error,
                    "lossless_pct": st.lossless_ratio() * 100.0,
                    "mode_counts": {
                        "ramp16": st.mode_counts[0],
                        "dpcm_lo": st.mode_counts[1],
                        "dpcm_hi": st.mode_counts[2],
                        "escape": st.mode_counts[3],
                    },
                    "dpcm_shift_counts": st.dpcm_shift_counts,
                })
            };

        let report = serde_json::json!({
            "schema": 1,
            "codec": "Block12bppV1",
            "platform": "windows-d3d12-hlsl",
            "adapter": gpu.adapter_name,
            "timestamp_frequency_hz": gpu.timestamp_freq,
            "golden_vectors": {
                "blocks": golden.len(),
                "pixels": g_pixels.len(),
                "mismatched_pixels": golden_mismatches,
                "first_diff": golden_first_diff,
                "psnr_db": golden_stats.psnr_db(),
                "max_channel_error_10bit": golden_stats.max_channel_error,
            },
            "frame_4k": {
                "width": width,
                "height": height,
                "blocks": encoded_a.len() / BLOCK_WORDS,
                "compressed_bytes": bytes_4k,
                "mismatched_pixels": frame4k_mismatches,
                "first_diff": frame4k_first_diff,
                "partial_slice_update_mismatches": partial_mismatches,
            },
            "timing_4k_32slices": {
                "direct_upload_srv_gpu_us": stats_us(direct_upload_gpu_us),
                "copy_plus_decode_gpu_us": stats_us(copy_plus_decode_gpu_us),
                "pure_shader_default_heap_gpu_us": stats_us(pure_shader_gpu_us),
                "pure_shader_single_dispatch_gpu_us": stats_us(pure_shader_single_gpu_us),
                "cpu_memcpy_upload_and_fence_wall_us": stats_us(cpu_upload_and_fence_us),
            },
            "quality_4k_quadrants": [
                quadrant_stats("ide_text_ui", 0, 0, 1920, 1080),
                quadrant_stats("smooth_10bit_gradient", 1920, 0, 1920, 1080),
                quadrant_stats("correlated_game_texture", 0, 1080, 1920, 1080),
                quadrant_stats("uniform_random_noise", 1920, 1080, 1920, 1080),
            ],
        });
        println!("{}", serde_json::to_string_pretty(&report)?);

        if golden_mismatches != 0 || frame4k_mismatches != 0 || partial_mismatches != 0 {
            return Err("HLSL decoder parity or partial slice verification failed".into());
        }
        Ok(())
    }
}
