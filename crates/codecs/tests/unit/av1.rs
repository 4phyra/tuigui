use super::*;
use crate::Decoder as _;

/// Whether this machine has a hardware AV1 pair, printing why not when it
/// has none. There is no software AV1 to fall back to, by design.
fn hw_backend() -> bool {
    match (Encoder::new(128, 128), Decoder::new()) {
        (Ok(_), Ok(_)) => true,
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("skipping: {e}");
            false
        }
    }
}

/// A decoder that has shown a picture keeps showing it when the stream
/// says nothing new.
#[test]
fn the_last_frame_is_the_answer_to_a_quiet_stream() {
    if !hw_backend() {
        return;
    }
    let mut decoder = Decoder::new().expect("a decoder");
    let mut encoder = Encoder::new(128, 128).expect("an encoder");
    let bgra = vec![0u8, 0, 255, 255].repeat(128 * 128);
    let frame = wire::Frame::Pixels {
        pixels: bgra,
        width: 128,
        height: 128,
    };
    let stream = crate::Encoder::encode(&mut encoder, &frame, false).expect("encode a frame");
    assert!(!stream.is_empty(), "the first frame carries its picture");

    let first = decoder
        .decode(&stream)
        .expect("decodes")
        .expect("a picture");
    let again = decoder.decode(&stream).expect("decodes");
    assert_eq!(
        again.as_ref().map(|f| f.rgb.as_slice()),
        Some(first.rgb.as_slice())
    );
}

/// A dmabuf's descriptor names the frame's own geometry: one object, one layer,
/// and the planes' offsets and pitches, with a duplicated fd the frame owns.
#[test]
fn a_dmabuf_descriptor_names_its_planes() {
    use std::os::fd::AsRawFd;

    let memfd = rustix::fs::memfd_create("drm-descriptor", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("a memfd");
    rustix::fs::ftruncate(&memfd, 4096).expect("size the memfd");
    let plane_fd = memfd.try_clone().expect("a second handle on the memfd");
    let dmabuf = crate::Dmabuf {
        width: 4,
        height: 2,
        format: DrmFourcc::Argb8888,
        modifier: DrmModifier::Linear,
        planes: vec![crate::DmabufPlane {
            fd: plane_fd,
            offset: 64,
            stride: 16,
        }],
    };

    let import = hw::drm_import(&dmabuf).expect("a DRM descriptor");
    let desc = &import.desc;
    assert_eq!(desc.nb_objects, 1);
    assert_eq!(desc.nb_layers, 1);
    assert_eq!(desc.layers[0].format, DrmFourcc::Argb8888 as u32);
    assert_eq!(desc.layers[0].nb_planes, 1);
    assert_eq!(desc.layers[0].planes[0].object_index, 0);
    assert_eq!(desc.layers[0].planes[0].offset, 64);
    assert_eq!(desc.layers[0].planes[0].pitch, 16);
    assert_eq!(desc.objects[0].size, 4096);
    assert_eq!(desc.objects[0].format_modifier, u64::from(DrmModifier::Linear));

    let dup = desc.objects[0].fd;
    assert_ne!(dup, memfd.as_raw_fd(), "the descriptor names its own copy");
    assert!(
        std::path::Path::new(&format!("/proc/self/fd/{dup}")).exists(),
        "the duplicated fd is open while the descriptor lives"
    );
    drop(import);
    assert!(
        !std::path::Path::new(&format!("/proc/self/fd/{dup}")).exists(),
        "the duplicated fd is closed with the descriptor"
    );
}

/// The GPU conversion and the codec, with no client and no compositor: a
/// B,G,R,A picture is uploaded to a VAAPI surface, converted to NV12 by
/// `scale_vaapi`, encoded by `av1_vaapi`, and decoded into pixels that are not
/// uniformly black.
///
/// This is the half of the dmabuf path that is code: the import of a client's
/// own buffer is the protocol's test. A VAAPI surface cannot stand in for one —
/// the driver exports those tiled, and the import takes linear buffers — so the
/// two are tested apart on purpose.
///
/// Off unless `TUIGUI_GPU_TESTS=1`: it is the driver's answer, not the code's.
#[test]
fn a_converted_surface_is_encoded_through_the_gpu() {
    use ffmpeg_next::ffi;

    if std::env::var_os("TUIGUI_GPU_TESTS").is_none() {
        eprintln!("skipping: TUIGUI_GPU_TESTS is not set");
        return;
    }
    if !hw_backend() {
        return;
    }
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Debug);
    // The driver's own floor for AV1 encode is 128x128 (av1_vaapi reports it),
    // so this is the smallest picture this path can carry.
    // Unaligned on purpose: AV1's coded size is the superblock-aligned one, and
    // the conversion must carry a window of any size.
    let (width, height) = (300u32, 300u32);

    // A B,G,R,A picture in system memory, filled with a gradient so a black
    // frame cannot pass by accident.
    let mut cpu = unsafe { frame::Frame::empty() };
    unsafe {
        let raw = cpu.as_mut_ptr();
        (*raw).format = AVPixelFormat::AV_PIX_FMT_BGRA as i32;
        (*raw).width = width as i32;
        (*raw).height = height as i32;
        assert!(
            ffi::av_frame_get_buffer(raw, 0) >= 0,
            "allocate the picture"
        );
        for y in 0..height as usize {
            let line = std::slice::from_raw_parts_mut(
                (*raw).data[0].add(y * (*raw).linesize[0] as usize),
                width as usize * 4,
            );
            for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&[(x * 2) as u8, (y * 2) as u8, 0x80, 0xff]);
            }
        }
    }

    let mut encoder = Encoder::new(width, height).expect("a hardware encoder");
    let device = encoder.device.as_ref().expect("the encoder's own device");
    let pool = hw::Frames::new(
        device,
        AVPixelFormat::AV_PIX_FMT_VAAPI,
        AVPixelFormat::AV_PIX_FMT_BGRA,
        width,
        height,
        4,
    )
    .expect("a B,G,R,A surface pool");
    let surface = hw::upload(&pool, &cpu).expect("upload the picture");
    let vpp = hw::Vpp::new(&pool, width, height, coded(width), coded(height))
        .expect("the conversion graph");
    let mut converted = vpp.push(&surface).expect("convert the picture");
    let stream = encoder.push(&mut converted, false).expect("encode the picture");
    assert!(!stream.is_empty(), "the first frame carries its picture");

    let mut decoder = Decoder::new().expect("a hardware decoder");
    let picture = decoder
        .decode(&stream)
        .expect("decode the encoder's own stream")
        .expect("a picture");
    let lit = picture
        .rgb
        .chunks_exact(3)
        .filter(|pixel| *pixel != [0, 0, 0])
        .count();
    assert!(
        lit > 0,
        "the decoded {}x{} frame is uniformly black",
        picture.width,
        picture.height
    );
}

/// AV1's coded size is the superblock-aligned one, and the decoder needs a
/// surface of that size: a window that is not a multiple of 8 must still make a
/// stream that decodes.
#[test]
fn an_unaligned_size_round_trips() {
    if !hw_backend() {
        return;
    }
    let (width, height) = (300u32, 300u32);
    let bgra = [0x40u8, 0x80, 0xc0, 0xff].repeat((width * height) as usize);
    let mut encoder = Encoder::new(width, height).expect("a hardware encoder");
    let frame = wire::Frame::Pixels {
        pixels: bgra,
        width,
        height,
    };
    let stream =
        crate::Encoder::encode(&mut encoder, &frame, false).expect("encode a frame");
    let mut decoder = Decoder::new().expect("a hardware decoder");
    match decoder.decode(&stream) {
        // The picture is the coded size, which is the drawn size rounded up to
        // the superblock: the decoder reports what the stream carries.
        Ok(Some(picture)) => assert!(
            picture.width >= width && picture.height >= height,
            "a {width}x{height} frame decoded as {}x{}",
            picture.width,
            picture.height
        ),
        Ok(None) => panic!("the encoder's first frame produced no picture"),
        Err(e) => panic!("decoding a {width}x{height} frame failed: {e}"),
    }
}
