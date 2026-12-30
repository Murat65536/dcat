// Allocations whose size depends on the model or the output resolution. wgpu
// panics when the GPU can't make them, so these report it as an error instead.

use pollster::block_on;
use wgpu::{
    Buffer, BufferDescriptor, BufferUsages, COPY_BUFFER_ALIGNMENT, COPY_BYTES_PER_ROW_ALIGNMENT,
    Device, ErrorFilter, Limits,
};

// Bytes in a row of RGBA pixels read back from the GPU, which pads each row
pub fn padded_row_bytes(width: u32) -> u64 {
    (u64::from(width) * 4).next_multiple_of(u64::from(COPY_BYTES_PER_ROW_ALIGNMENT))
}

// Check that the GPU can render and read back a frame of this size
pub fn check_frame_size(width: u32, height: u32, limits: &Limits) -> Result<(), String> {
    let max = limits.max_texture_dimension_2d;
    if width > max || height > max {
        return Err(format!(
            "{width}x{height} is too large for this GPU, which can render up to {max}x{max}"
        ));
    }
    let bytes = padded_row_bytes(width) * u64::from(height);
    if bytes > limits.max_buffer_size {
        return Err(format!(
            "{width}x{height} is too large for this GPU: the frame needs {}, but the limit is {}",
            format_bytes(bytes),
            format_bytes(limits.max_buffer_size)
        ));
    }
    Ok(())
}

// Check that part of a model, like its vertices, fits in a buffer
fn check_model_buffer(part: &str, bytes: u64, limits: &Limits) -> Result<(), String> {
    if bytes > limits.max_buffer_size {
        return Err(format!(
            "model is too large for this GPU: its {part} need {}, but the limit is {}",
            format_bytes(bytes),
            format_bytes(limits.max_buffer_size)
        ));
    }
    Ok(())
}

// Do one step that takes GPU memory, failing if there isn't enough. Anything it
// creates is unusable then, so filling it has to be a separate step.
pub fn allocate<T>(device: &Device, what: &str, step: impl FnOnce() -> T) -> Result<T, String> {
    let scope = device.push_error_scope(ErrorFilter::OutOfMemory);
    let result = step();
    match block_on(scope.pop()) {
        Some(_) => Err(format!("the GPU ran out of memory for the {what}")),
        None => Ok(result),
    }
}

// Upload part of a model, like its vertices, to a buffer of its own
pub fn upload_model_buffer(
    device: &Device,
    part: &str,
    contents: &[u8],
    usage: BufferUsages,
) -> Result<Buffer, String> {
    // Mapped buffers can't be empty and need an aligned size
    let size = (contents.len() as u64)
        .next_multiple_of(COPY_BUFFER_ALIGNMENT)
        .max(COPY_BUFFER_ALIGNMENT);
    check_model_buffer(part, size, &device.limits())?;

    let what = format!("model's {part}");
    let buffer = allocate(device, &what, || {
        device.create_buffer(&BufferDescriptor {
            label: Some(&format!("Model Buffer: {part}")),
            size,
            usage,
            mapped_at_creation: true,
        })
    })?;
    buffer
        .get_mapped_range_mut(..)
        .map_err(|error| format!("can't upload the {what}: {error}"))?
        .slice(..contents.len())
        .copy_from_slice(contents);
    buffer.unmap();
    Ok(buffer)
}

fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = (1u64 << 20) as f64;
    const GIB: f64 = (1u64 << 30) as f64;
    let bytes = bytes as f64;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else {
        format!("{:.1} MiB", bytes / MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(max_texture_dimension_2d: u32, max_buffer_size: u64) -> Limits {
        Limits {
            max_texture_dimension_2d,
            max_buffer_size,
            ..Limits::default()
        }
    }

    #[test]
    fn frame_size_is_limited_by_the_gpu() {
        let limits = limits(16384, 2 << 30);
        assert_eq!(check_frame_size(1024, 1024, &limits), Ok(()));
        assert_eq!(check_frame_size(16384, 16384, &limits), Ok(()));
        for (width, height) in [(16385, 1), (1, 16385)] {
            assert_eq!(
                check_frame_size(width, height, &limits),
                Err(format!(
                    "{width}x{height} is too large for this GPU, \
                     which can render up to 16384x16384"
                ))
            );
        }
    }

    // 4 GiB, which doesn't fit in 32 bits
    #[test]
    fn huge_frames_dont_overflow() {
        assert_eq!(padded_row_bytes(32768) * 32768, 4 << 30);
        assert_eq!(
            check_frame_size(32768, 32768, &limits(32768, 1 << 40)),
            Ok(())
        );
        assert_eq!(
            check_frame_size(32768, 32768, &limits(32768, 2 << 30)),
            Err(
                "32768x32768 is too large for this GPU: the frame needs 4.0 GiB, \
                 but the limit is 2.0 GiB"
                    .into()
            )
        );
    }

    #[test]
    fn rows_are_padded_for_readback() {
        assert_eq!(padded_row_bytes(1), 256);
        assert_eq!(padded_row_bytes(64), 256);
        assert_eq!(padded_row_bytes(65), 512);
    }

    #[test]
    fn model_buffers_are_limited_by_the_gpu() {
        let limits = limits(8192, 256 << 20);
        assert_eq!(check_model_buffer("vertices", 256 << 20, &limits), Ok(()));
        assert_eq!(
            check_model_buffer("vertices", 3 << 30, &limits),
            Err(
                "model is too large for this GPU: its vertices need 3.0 GiB, \
                 but the limit is 256.0 MiB"
                    .into()
            )
        );
    }
}
