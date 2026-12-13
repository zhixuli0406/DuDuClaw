//! Session-local opset 11 Resize for the pinned silueta graph. Rounding
//! differences in bilinear interpolation propagate through dynamic quantization.
//! Keep the same order of f32 operations on both ARM and x86.
use ort::{
    operator::{
        BoxedKernel, ComputeContext, KernelContext, Operator, OperatorInput, OperatorOutput,
    },
    value::TensorElementType,
};

pub(super) struct SiluetaResize;

impl Operator for SiluetaResize {
    type Kernel<'a> = BoxedKernel<'a>;

    fn name(&self) -> &str {
        "Resize"
    }

    fn versions(&self) -> std::ops::RangeInclusive<u32> {
        11..=11
    }

    fn inputs(&self) -> impl IntoIterator<Item = OperatorInput> {
        use TensorElementType::{Float32, Int64};
        [Float32, Float32, Float32, Int64].map(OperatorInput::required)
    }

    fn outputs(&self) -> impl IntoIterator<Item = OperatorOutput> {
        [OperatorOutput::required(TensorElementType::Float32)]
    }

    fn create_kernel<'a>(&self, ctx: &KernelContext<'a>) -> ort::Result<Self::Kernel<'a>> {
        if ctx.get::<String>("mode").as_deref() != Some("linear")
            || ctx
                .get::<String>("coordinate_transformation_mode")
                .as_deref()
                != Some("pytorch_half_pixel")
            || ctx.get::<i64>("exclude_outside") != Some(0)
        {
            return Err(ort::Error::new("unsupported silueta Resize attributes"));
        }
        Ok(Box::new(resize))
    }
}

fn resize(ctx: &ComputeContext) -> ort::Result<()> {
    let input = ctx
        .input(0)?
        .ok_or_else(|| ort::Error::new("missing Resize input"))?;
    let sizes = ctx
        .input(3)?
        .ok_or_else(|| ort::Error::new("missing Resize sizes"))?;
    let (shape, pixels) = input.try_extract_tensor::<f32>()?;
    let (_, dims) = sizes.try_extract_tensor::<i64>()?;
    let (n, m) = dimensions(shape, dims)
        .ok_or_else(|| ort::Error::new("unsupported silueta Resize dimensions"))?;
    let mut dst = ctx
        .output(0, dims.to_vec())?
        .ok_or_else(|| ort::Error::new("missing Resize output"))?;
    let (_, output) = dst.try_extract_tensor_mut::<f32>()?;
    bilinear(pixels, n, output, m);
    Ok(())
}

// The verified graph only uses square NCHW inputs and integer upscales.
// Reject any other shape before allocating the output or indexing the tensor.
fn dimensions(input: &[i64], output: &[i64]) -> Option<(usize, usize)> {
    match (input, output) {
        ([1, c, n, w], [1, channels, m, width])
            if c == channels
                && (1..=512).contains(c)
                && n == w
                && m == width
                && matches!(n, 10 | 20 | 40 | 80 | 160)
                && (*m == 2 * n || *m == 320)
                && (*c == 1 || *m == 2 * n)
                && c * m * m <= 64 * 320 * 320 =>
        {
            Some((*n as usize, *m as usize))
        }
        _ => None,
    }
}

fn bilinear(input: &[f32], n: usize, output: &mut [f32], m: usize) {
    // ONNX pytorch_half_pixel, clamped at both image boundaries.
    let scale = (m / n) as f32;
    let axis: Vec<_> = (0..m)
        .map(|i| {
            let pos = ((i as f32 + 0.5) / scale - 0.5).clamp(0.0, (n - 1) as f32);
            let lo = pos as usize;
            (lo, (lo + 1).min(n - 1), pos - lo as f32)
        })
        .collect();
    for (frame, up) in input
        .chunks_exact(n * n)
        .zip(output.chunks_exact_mut(m * m))
    {
        for (&(y0, y1, wy), row) in axis.iter().zip(up.chunks_exact_mut(m)) {
            let top = &frame[y0 * n..][..n];
            let bottom = &frame[y1 * n..][..n];
            for (&(x0, x1, wx), dest) in axis.iter().zip(row) {
                let a = top[x0] * (1.0 - wx) + top[x1] * wx;
                let b = bottom[x0] * (1.0 - wx) + bottom[x1] * wx;
                *dest = a * (1.0 - wy) + b * wy;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_pixel_corners_interpolation_and_channel_isolation() {
        let mut out = [0.0; 32];
        bilinear(&[0., 4., 8., 12., -1., -1., -1., -1.], 2, &mut out, 4);
        assert_eq!(
            &out[..16],
            &[0., 1., 3., 4., 2., 3., 5., 6., 6., 7., 9., 10., 8., 9., 11., 12.]
        );
        assert_eq!(&out[16..], &[-1.; 16]);
    }

    #[test]
    fn pinned_graph_geometry_only() {
        for n in [10, 20, 40, 80, 160] {
            assert!(dimensions(&[1, 64, n, n], &[1, 64, n * 2, n * 2]).is_some());
            assert!(dimensions(&[1, 1, n, n], &[1, 1, 320, 320]).is_some());
        }
        let input = [1, 32, 20, 20];
        for invalid in [
            &[1, 32, 40][..],
            &[1, 32, 40, 41],
            &[1, 16, 40, 40],
            &[1, 32, 320, 320],
            &[1, 32, i64::MAX, i64::MAX],
        ] {
            assert!(dimensions(&input, invalid).is_none());
        }
        assert!(dimensions(&[1, 512, 160, 160], &[1, 512, 320, 320]).is_none());
    }
}
