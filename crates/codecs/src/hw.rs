//! The hardware-frame plumbing `ffmpeg-next` does not wrap.
//!
//! Device contexts, frame-pool contexts, moving a picture into or out of a
//! hardware surface, and the `get_format` callback that refuses to decode in
//! software all go through `ffmpeg::ffi` here. Everything above this module
//! works through these wrappers, so the raw pointers and the ownership rules
//! are in one place.

use std::ffi::c_void;
use std::io;

use ffmpeg_next::ffi;
use ffmpeg_next::frame;

/// A failure from the FFmpeg C API, with what was being attempted.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn failure(what: &str, code: i32) -> io::Error {
    io::Error::other(format!("{what}: {}", ffmpeg_next::Error::from(code)))
}

/// An owned reference to a hardware device (`AVHWDeviceContext`).
pub struct Device(*mut ffi::AVBufferRef);

impl Device {
    /// Open a hardware device of `kind`.
    ///
    /// This is the hardware probe: the driver is initialised here, so a
    /// machine without one fails here and not at the first picture.
    ///
    /// VAAPI is asked for the driver's default first — a display-backed device
    /// when there is one — and then for each DRM render node in turn. FFmpeg's
    /// "default" VAAPI device is an empty `AVVAAPIDeviceContext.display`, which
    /// a machine with no X or Wayland display cannot initialise, so the render
    /// nodes are the real candidates on a headless box. Each is tried by
    /// opening it, so a node that exists but cannot decode still fails the
    /// probe; the node list is a list of guesses, never a decision.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn open(kind: ffi::AVHWDeviceType) -> Result<Self, io::Error> {
        let mut last = match Self::create(kind, None) {
            Ok(device) => return Ok(device),
            Err(e) => e,
        };
        if kind == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI {
            for path in render_nodes() {
                match Self::create(kind, Some(&path)) {
                    Ok(device) => return Ok(device),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    /// Create one device, by name or with the driver's own default.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn create(kind: ffi::AVHWDeviceType, device: Option<&str>) -> Result<Self, io::Error> {
        let device = match device {
            Some(device) => Some(
                std::ffi::CString::new(device)
                    .map_err(|_| io::Error::other("a device path with a NUL in it"))?,
            ),
            None => None,
        };
        unsafe {
            let mut reference: *mut ffi::AVBufferRef = std::ptr::null_mut();
            let code = ffi::av_hwdevice_ctx_create(
                &mut reference,
                kind,
                device
                    .as_ref()
                    .map_or(std::ptr::null(), |device| device.as_ptr()),
                std::ptr::null_mut(),
                0,
            );
            if code < 0 {
                return Err(failure("creating the hardware device", code));
            }
            Ok(Self(reference))
        }
    }

    /// The reference to hand to a codec context.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn reference(&self) -> *mut ffi::AVBufferRef {
        self.0
    }
}

/// The DRM render nodes this machine exposes, in name order.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn render_nodes() -> Vec<String> {
    let mut nodes: Vec<String> = std::fs::read_dir("/dev/dri")
        .map(|entries| {
            entries
                .filter_map(|entry| Some(entry.ok()?.file_name().into_string().ok()?))
                .filter(|name| name.starts_with("renderD"))
                .map(|name| format!("/dev/dri/{name}"))
                .collect()
        })
        .unwrap_or_default();
    nodes.sort();
    nodes
}

impl Drop for Device {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        unsafe { ffi::av_buffer_unref(&mut self.0) }
    }
}

// SAFETY: an AVBufferRef is atomically reference-counted (`av_buffer_ref` and
// `av_buffer_unref` are thread-safe), and owning the reference moves no other
// state with it.
unsafe impl Send for Device {}

/// An owned reference to a hardware frame pool (`AVHWFramesContext`).
pub struct Frames(*mut ffi::AVBufferRef);

impl Frames {
    /// A pool of `format` surfaces whose system-memory layout is `sw_format`.
    ///
    /// `pool` is how many surfaces may be alive at once; an encoder keeps a
    /// few references while it works, so the pool is generous.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(
        device: &Device,
        format: ffi::AVPixelFormat,
        sw_format: ffi::AVPixelFormat,
        width: u32,
        height: u32,
        pool: i32,
    ) -> Result<Self, io::Error> {
        unsafe {
            let reference = ffi::av_hwframe_ctx_alloc(device.reference());
            if reference.is_null() {
                return Err(io::Error::other("allocating a hardware frame pool failed"));
            }
            let context = (*reference).data as *mut ffi::AVHWFramesContext;
            (*context).format = format;
            (*context).sw_format = sw_format;
            (*context).width = width as i32;
            (*context).height = height as i32;
            (*context).initial_pool_size = pool;
            let code = ffi::av_hwframe_ctx_init(reference);
            if code < 0 {
                let mut reference = reference;
                ffi::av_buffer_unref(&mut reference);
                return Err(failure("initialising the hardware frame pool", code));
            }
            Ok(Self(reference))
        }
    }

    /// The reference to attach to an encoder's context.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn reference(&self) -> *mut ffi::AVBufferRef {
        self.0
    }
}

impl Drop for Frames {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        unsafe { ffi::av_buffer_unref(&mut self.0) }
    }
}

// SAFETY: as for `Device`: the reference is atomically reference-counted and
// the pool it names is only touched through this owner.
unsafe impl Send for Frames {}

/// Upload the system-memory frame `cpu` into a fresh surface of `frames`.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn upload(frames: &Frames, cpu: &frame::Frame) -> Result<frame::Frame, io::Error> {
    let mut surface = unsafe { frame::Frame::empty() };
    unsafe {
        let code = ffi::av_hwframe_get_buffer(frames.reference(), surface.as_mut_ptr(), 0);
        if code < 0 {
            return Err(failure("allocating a hardware surface", code));
        }
        let code = ffi::av_hwframe_transfer_data(surface.as_mut_ptr(), cpu.as_ptr(), 0);
        if code < 0 {
            return Err(failure("uploading a picture to the hardware", code));
        }
    }
    Ok(surface)
}

/// Copy the hardware surface `surface` back to system memory as NV12.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn download(
    surface: &frame::Frame,
    width: u32,
    height: u32,
) -> Result<frame::Frame, io::Error> {
    let mut cpu = unsafe { frame::Frame::empty() };
    unsafe {
        let raw = cpu.as_mut_ptr();
        (*raw).format = ffi::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
        (*raw).width = width as i32;
        (*raw).height = height as i32;
        let code = ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), surface.as_ptr(), 0);
        if code < 0 {
            return Err(failure("downloading a picture from the hardware", code));
        }
    }
    Ok(cpu)
}

/// A fresh system-memory NV12 picture of `width` x `height`.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn nv12(width: u32, height: u32) -> Result<frame::Frame, io::Error> {
    let mut picture = unsafe { frame::Frame::empty() };
    unsafe {
        let raw = picture.as_mut_ptr();
        (*raw).format = ffi::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
        (*raw).width = width as i32;
        (*raw).height = height as i32;
        let code = ffi::av_frame_get_buffer(raw, 0);
        if code < 0 {
            return Err(failure("allocating a picture", code));
        }
    }
    Ok(picture)
}

/// Fill `picture`'s NV12 planes from tightly packed `y` and `uv` planes,
/// honouring the picture's own strides.
///
/// `uv` is the interleaved chroma plane at `2 * ceil(width / 2)` bytes per
/// row, `ceil(height / 2)` rows: the tight NV12 layout, which is what
/// `yuvutils-rs` hands out and takes back.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn fill_nv12(picture: &mut frame::Frame, y: &[u8], uv: &[u8], width: u32, height: u32) {
    unsafe {
        let raw = picture.as_mut_ptr();
        let y_stride = (*raw).linesize[0] as usize;
        let uv_stride = (*raw).linesize[1] as usize;
        let (w, h) = (width as usize, height as usize);
        let uv_row = w.div_ceil(2) * 2;
        for row in 0..h {
            std::ptr::copy_nonoverlapping(
                y[row * w..].as_ptr(),
                (*raw).data[0].add(row * y_stride),
                w,
            );
        }
        for row in 0..h.div_ceil(2) {
            std::ptr::copy_nonoverlapping(
                uv[row * uv_row..].as_ptr(),
                (*raw).data[1].add(row * uv_stride),
                uv_row,
            );
        }
    }
}

/// The Y and interleaved UV planes of an NV12 picture, copied tight.
///
/// The copy is what makes odd widths and padded strides disappear: the
/// conversion library requires chroma rows exactly `2 * ceil(width / 2)`
/// bytes wide, and a codec's `linesize` is padded to its own alignment.
/// Returns the planes and the chroma row width.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn nv12_planes(picture: &frame::Frame) -> Result<(Vec<u8>, Vec<u8>, u32), io::Error> {
    unsafe {
        let raw = picture.as_ptr();
        if (*raw).format != ffi::AVPixelFormat::AV_PIX_FMT_NV12 as i32 {
            return Err(io::Error::other(format!(
                "a decoded picture is {:?}, not NV12",
                (*raw).format
            )));
        }
        let width = (*raw).width as usize;
        let height = (*raw).height as usize;
        let y_stride = (*raw).linesize[0] as usize;
        let uv_stride = (*raw).linesize[1] as usize;
        let uv_row = width.div_ceil(2) * 2;
        let uv_height = height.div_ceil(2);
        let mut y = vec![0u8; width * height];
        let mut uv = vec![0u8; uv_row * uv_height];
        for row in 0..height {
            std::ptr::copy_nonoverlapping(
                (*raw).data[0].add(row * y_stride),
                y[row * width..].as_mut_ptr(),
                width,
            );
        }
        for row in 0..uv_height {
            std::ptr::copy_nonoverlapping(
                (*raw).data[1].add(row * uv_stride),
                uv[row * uv_row..].as_mut_ptr(),
                uv_row,
            );
        }
        Ok((y, uv, uv_row as u32))
    }
}

/// Whether `frame` lives on a hardware surface rather than in system memory.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub fn is_hardware(frame: &frame::Frame) -> bool {
    unsafe { !(*frame.as_ptr()).hw_frames_ctx.is_null() }
}

/// Ask an encoder to emit each picture before taking the next.
///
/// VAAPI's `async_depth` (default 2) lets the encoder hold the first pictures
/// back while it works ahead, which makes the opening frames of a stream
/// arrive late and empty. The control is set only when the encoder has one;
/// an encoder without it (V4L2 M2M) is already synchronous.
///
/// # Safety
///
/// `context` must be a live, unopened encoder context.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub unsafe fn emit_each_frame(context: *mut ffi::AVCodecContext) -> Result<(), io::Error> {
    unsafe {
        let name = c"async_depth";
        let option = ffi::av_opt_find((*context).priv_data, name.as_ptr(), std::ptr::null(), 0, 0);
        if option.is_null() {
            return Ok(());
        }
        let code = ffi::av_opt_set_int((*context).priv_data, name.as_ptr(), 1, 0);
        if code < 0 {
            return Err(failure("setting async_depth", code));
        }
        Ok(())
    }
}

/// Attach a frame pool to an encoder context that has not been opened yet.
///
/// # Safety
///
/// `context` must be a live, unopened codec context.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub unsafe fn set_frames(context: *mut ffi::AVCodecContext, frames: &Frames) {
    unsafe {
        (*context).hw_frames_ctx = ffi::av_buffer_ref(frames.reference());
    }
}

/// Attach a device to a decoder context that has not been opened yet.
///
/// # Safety
///
/// `context` must be a live, unopened codec context.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub unsafe fn set_device(context: *mut ffi::AVCodecContext, device: &Device) {
    unsafe {
        (*context).hw_device_ctx = ffi::av_buffer_ref(device.reference());
    }
}

/// A client's dmabuf as an FFmpeg `DRM_PRIME` frame: the descriptor and the
/// dup'd fds live exactly as long as the returned frame.
///
/// The frame carries its own `DRM_PRIME` frames context, built from the first
/// render node, because a frame without one cannot be mapped into a hardware
/// surface. `sw_format` is the system-memory format the pixels are in, which is
/// what tells the mapping which VAAPI fourcc to import as.
#[cfg_attr(feature = "tracy", tracing::instrument(name = "codec.drm_frame", skip_all))]
pub fn drm_frame(
    dmabuf: &crate::Dmabuf,
    sw_format: ffi::AVPixelFormat,
) -> Result<frame::Frame, io::Error> {
    // The descriptor first: a failure here must not leave a frames context
    // un-referenced, so the context is made only once the frame has geometry.
    let mut import = drm_import(dmabuf)?;
    let frames = drm_frames(dmabuf, sw_format)?;
    let desc_ptr = &mut import.desc as *mut ffi::AVDRMFrameDescriptor;
    let opaque = Box::into_raw(import);
    // SAFETY: the frame is fresh and owned by this call; the buffer owns the
    // descriptor and closes the dup'd fds when the last reference goes.
    unsafe {
        let mut frame = frame::Frame::empty();
        let buffer = ffi::av_buffer_create(
            desc_ptr.cast(),
            std::mem::size_of::<ffi::AVDRMFrameDescriptor>(),
            Some(free_drm_import),
            opaque.cast(),
            0,
        );
        if buffer.is_null() {
            drop(Box::from_raw(opaque as *mut DrmImport));
            let mut frames = frames;
            ffi::av_buffer_unref(&mut frames);
            return Err(io::Error::other("allocating a dmabuf frame buffer failed"));
        }
        let raw = frame.as_mut_ptr();
        (*raw).buf[0] = buffer;
        (*raw).data[0] = desc_ptr.cast();
        (*raw).format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
        (*raw).width = dmabuf.width as i32;
        (*raw).height = dmabuf.height as i32;
        (*raw).hw_frames_ctx = frames;
        Ok(frame)
    }
}

/// The descriptor a dmabuf frame is built from: one DRM object, one layer, and
/// the planes' offsets and pitches, with the fds duplicated into it.
///
/// Split from [`drm_frame`] so the geometry can be checked without a GPU: the
/// descriptor is the part VAAPI reads, and it must name exactly what the client
/// committed.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub(crate) fn drm_import(dmabuf: &crate::Dmabuf) -> Result<Box<DrmImport>, io::Error> {
    use std::os::fd::{AsRawFd, OwnedFd};

    if dmabuf.planes.is_empty() {
        return Err(io::Error::other("a dmabuf with no planes"));
    }
    if dmabuf.planes.len() > ffi::AV_DRM_MAX_PLANES as usize {
        return Err(io::Error::other(format!(
            "a dmabuf with {} planes, and DRM describes at most {}",
            dmabuf.planes.len(),
            ffi::AV_DRM_MAX_PLANES as u32
        )));
    }
    // One DRM object: FFmpeg's VAAPI import refuses a descriptor with more, and
    // a plane in a second file is a second object even when the format has room
    // for it.
    let mut objects: Vec<(u64, u64, OwnedFd)> = Vec::new();
    for plane in &dmabuf.planes {
        let stat = rustix::fs::fstat(&plane.fd)
            .map_err(|e| io::Error::other(format!("fstat on a dmabuf plane: {e}")))?;
        let key = (stat.st_dev, stat.st_ino);
        if !objects.iter().any(|(dev, ino, _)| (*dev, *ino) == key) {
            let fd = rustix::io::dup(&plane.fd)
                .map_err(|e| io::Error::other(format!("dup on a dmabuf plane: {e}")))?;
            objects.push((key.0, key.1, fd));
        }
    }
    if objects.len() != 1 {
        return Err(io::Error::other(format!(
            "the dmabuf is made of {} separate DRM objects, and VAAPI imports exactly one",
            objects.len()
        )));
    }

    let mut desc: ffi::AVDRMFrameDescriptor = unsafe { std::mem::zeroed() };
    let size = rustix::fs::fstat(&objects[0].2)
        .map_err(|e| io::Error::other(format!("fstat on a dmabuf object: {e}")))?
        .st_size;
    desc.nb_objects = 1;
    desc.objects[0].fd = objects[0].2.as_raw_fd();
    desc.objects[0].size = size as usize;
    desc.objects[0].format_modifier = dmabuf.modifier.into();
    desc.nb_layers = 1;
    desc.layers[0].format = dmabuf.format as u32;
    desc.layers[0].nb_planes = dmabuf.planes.len() as i32;
    for (index, plane) in dmabuf.planes.iter().enumerate() {
        desc.layers[0].planes[index].object_index = 0;
        desc.layers[0].planes[index].offset = plane.offset as isize;
        desc.layers[0].planes[index].pitch = plane.stride as isize;
    }
    Ok(Box::new(DrmImport {
        desc,
        _fds: objects.into_iter().map(|(_, _, fd)| fd).collect(),
    }))
}

/// What a dmabuf frame's buffer owns: the descriptor FFmpeg reads, and the
/// dup'd fds it must close when the buffer dies.
pub(crate) struct DrmImport {
    pub(crate) desc: ffi::AVDRMFrameDescriptor,
    /// Held rather than read: dropping it is what closes the descriptors the
    /// frame was built from.
    pub(crate) _fds: Vec<std::os::fd::OwnedFd>,
}

/// # Safety
///
/// Called by libavutil with the `opaque` pointer [`drm_frame`] handed to
/// `av_buffer_create`, which is a `Box<DrmImport>`.
unsafe extern "C" fn free_drm_import(opaque: *mut c_void, _data: *mut u8) {
    if !opaque.is_null() {
        // SAFETY: the pointer came from `Box::into_raw` in `drm_frame`.
        unsafe { drop(Box::from_raw(opaque as *mut DrmImport)) };
    }
}

/// A `DRM_PRIME` frames context for one dmabuf, and nothing else: it exists so
/// the frame has a device to be mapped from. `None` of a render node is the
/// machine having no GPU import path, which the caller reports.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn drm_frames(
    dmabuf: &crate::Dmabuf,
    sw_format: ffi::AVPixelFormat,
) -> Result<*mut ffi::AVBufferRef, io::Error> {
    let node = render_nodes()
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("no /dev/dri/renderD* node to import a dmabuf with"))?;
    let node = std::ffi::CString::new(node)
        .map_err(|_| io::Error::other("a render node path with a NUL in it"))?;
    unsafe {
        let mut device: *mut ffi::AVBufferRef = std::ptr::null_mut();
        let code = ffi::av_hwdevice_ctx_create(
            &mut device,
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_DRM,
            node.as_ptr(),
            std::ptr::null_mut(),
            0,
        );
        if code < 0 {
            return Err(failure("opening the DRM device for a dmabuf", code));
        }
        let frames = ffi::av_hwframe_ctx_alloc(device);
        ffi::av_buffer_unref(&mut device);
        if frames.is_null() {
            return Err(io::Error::other("allocating a DRM frame pool failed"));
        }
        let context = (*frames).data as *mut ffi::AVHWFramesContext;
        (*context).format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME;
        (*context).sw_format = sw_format;
        (*context).width = dmabuf.width as i32;
        (*context).height = dmabuf.height as i32;
        let code = ffi::av_hwframe_ctx_init(frames);
        if code < 0 {
            let mut frames = frames;
            ffi::av_buffer_unref(&mut frames);
            return Err(failure("initialising the DRM frame pool", code));
        }
        Ok(frames)
    }
}

/// Map a `DRM_PRIME` frame into a surface of `frames`, which is where the
/// pixels already are: the surface is created around the client's memory, so
/// nothing is copied and nothing is downloaded.
#[cfg_attr(feature = "tracy", tracing::instrument(name = "codec.map_drm", skip_all))]
pub fn map_drm(
    frames: &Frames,
    drm: &frame::Frame,
    width: u32,
    height: u32,
) -> Result<frame::Frame, io::Error> {
    unsafe {
        let mut surface = frame::Frame::empty();
        let raw = surface.as_mut_ptr();
        (*raw).format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32;
        (*raw).width = width as i32;
        (*raw).height = height as i32;
        (*raw).hw_frames_ctx = ffi::av_buffer_ref(frames.reference());
        let code = ffi::av_hwframe_map(raw, drm.as_ptr(), ffi::AV_HWFRAME_MAP_READ as i32);
        if code < 0 {
            return Err(failure("mapping a dmabuf into a VAAPI surface", code));
        }
        Ok(surface)
    }
}

/// The GPU's own colour conversion: `scale_vaapi` from the imported pixels to
/// the encoder's NV12, through a filter graph held for the stream's lifetime.
pub struct Vpp {
    graph: *mut ffi::AVFilterGraph,
    source: *mut ffi::AVFilterContext,
    sink: *mut ffi::AVFilterContext,
}

impl Vpp {
    /// A graph that takes VAAPI frames from `input` at `width` x `height` and
    /// answers NV12 VAAPI surfaces of `coded_width` x `coded_height`.
    ///
    /// The colour values are the stream's own: full range, BT.601, the pair the
    /// decoder reads back out of the encoder's headers.
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    pub fn new(
        input: &Frames,
        width: u32,
        height: u32,
        coded_width: u32,
        coded_height: u32,
    ) -> Result<Self, io::Error> {
        unsafe {
            let mut graph = ffi::avfilter_graph_alloc();
            if graph.is_null() {
                return Err(io::Error::other("allocating a filter graph failed"));
            }
            let source = match filter(graph, "buffer") {
                Ok(source) => source,
                Err(e) => {
                    ffi::avfilter_graph_free(&mut graph);
                    return Err(e);
                }
            };
            let parameters = ffi::av_buffersrc_parameters_alloc();
            if parameters.is_null() {
                ffi::avfilter_graph_free(&mut graph);
                return Err(io::Error::other("allocating buffersrc parameters failed"));
            }
            (*parameters).format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as i32;
            (*parameters).width = width as i32;
            (*parameters).height = height as i32;
            (*parameters).time_base = ffi::AVRational { num: 1, den: 30 };
            (*parameters).hw_frames_ctx = ffi::av_buffer_ref(input.reference());
            let code = ffi::av_buffersrc_parameters_set(source, parameters);
            // The source filter took its own reference to the pool; this one is
            // the parameters' and is released here.
            ffi::av_buffer_unref(&mut (*parameters).hw_frames_ctx);
            ffi::av_free(parameters.cast());
            if code < 0 {
                ffi::avfilter_graph_free(&mut graph);
                return Err(failure("configuring the filter graph's input", code));
            }
            let code = ffi::avfilter_init_str(source, std::ptr::null());
            if code < 0 {
                ffi::avfilter_graph_free(&mut graph);
                return Err(failure("initialising the filter graph's input", code));
            }
            let scale = match filter(graph, "scale_vaapi") {
                Ok(scale) => scale,
                Err(e) => {
                    ffi::avfilter_graph_free(&mut graph);
                    return Err(e);
                }
            };
            let args = std::ffi::CString::new(format!(
                "w={coded_width}:h={coded_height}:format=nv12:out_range=full:out_color_matrix=smpte170m"
            ))
            .map_err(|_| io::Error::other("a filter argument with a NUL in it"))?;
            let code = ffi::avfilter_init_str(scale, args.as_ptr());
            if code < 0 {
                ffi::avfilter_graph_free(&mut graph);
                return Err(failure("configuring scale_vaapi", code));
            }
            let sink = match filter(graph, "buffersink") {
                Ok(sink) => sink,
                Err(e) => {
                    ffi::avfilter_graph_free(&mut graph);
                    return Err(e);
                }
            };
            let code = ffi::avfilter_init_str(sink, std::ptr::null());
            if code < 0 {
                ffi::avfilter_graph_free(&mut graph);
                return Err(failure("initialising the filter graph's output", code));
            }
            ffi::avfilter_link(source, 0, scale, 0);
            ffi::avfilter_link(scale, 0, sink, 0);
            let code = ffi::avfilter_graph_config(graph, std::ptr::null_mut());
            if code < 0 {
                ffi::avfilter_graph_free(&mut graph);
                return Err(failure("configuring the conversion graph", code));
            }
            Ok(Self { graph, source, sink })
        }
    }

    /// Push one frame in and take the converted surface out.
    #[cfg_attr(feature = "tracy", tracing::instrument(name = "codec.vpp", skip_all))]
    pub fn push(&self, frame: &frame::Frame) -> Result<frame::Frame, io::Error> {
        unsafe {
            let code = ffi::av_buffersrc_add_frame_flags(
                self.source,
                frame.as_ptr() as *mut ffi::AVFrame,
                ffi::AV_BUFFERSRC_FLAG_KEEP_REF as i32,
            );
            if code < 0 {
                return Err(failure("sending a frame to the conversion", code));
            }
            let mut out = frame::Frame::empty();
            let code = ffi::av_buffersink_get_frame(self.sink, out.as_mut_ptr());
            if code < 0 {
                return Err(failure("taking a converted frame", code));
            }
            Ok(out)
        }
    }
}

/// One filter from `graph`'s pool, by the name FFmpeg knows it by.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
fn filter(
    graph: *mut ffi::AVFilterGraph,
    name: &str,
) -> Result<*mut ffi::AVFilterContext, io::Error> {
    let name = std::ffi::CString::new(name)
        .map_err(|_| io::Error::other("a filter name with a NUL in it"))?;
    unsafe {
        let definition = ffi::avfilter_get_by_name(name.as_ptr());
        if definition.is_null() {
            return Err(io::Error::other(format!(
                "{} is not built into this ffmpeg",
                name.to_string_lossy()
            )));
        }
        let context = ffi::avfilter_graph_alloc_filter(graph, definition, name.as_ptr());
        if context.is_null() {
            return Err(io::Error::other(format!(
                "allocating a {} filter failed",
                name.to_string_lossy()
            )));
        }
        Ok(context)
    }
}

impl Drop for Vpp {
    #[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
    fn drop(&mut self) {
        unsafe { ffi::avfilter_graph_free(&mut self.graph) }
    }
}

// SAFETY: the graph and its filters are owned by this value alone, and a
// filter graph is only touched by the thread that pushes into it.
unsafe impl Send for Vpp {}

/// Make a decoder accept only `format`, and nothing else.
///
/// The decoder asks [`get_format`] what to return; a format list without
/// `format` answers `AV_PIX_FMT_NONE`, which fails the decode. That is the
/// guarantee that no software picture is ever produced as a fallback.
///
/// # Safety
///
/// `context` must be a live, unopened codec context.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
pub unsafe fn demand(context: *mut ffi::AVCodecContext, format: ffi::AVPixelFormat) {
    unsafe {
        (*context).opaque = format as usize as *mut c_void;
        (*context).get_format = Some(get_format);
    }
}

/// The `get_format` callback installed by [`demand`].
///
/// # Safety
///
/// Called by libavcodec with a live context whose `opaque` is the demanded
/// format, and a `AV_PIX_FMT_NONE`-terminated list of formats.
#[cfg_attr(feature = "tracy", tracing::instrument(skip_all))]
unsafe extern "C" fn get_format(
    context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    unsafe {
        let wanted = (*context).opaque as usize;
        let mut format = formats;
        while *format != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *format as usize == wanted {
                return *format;
            }
            format = format.add(1);
        }
        ffi::AVPixelFormat::AV_PIX_FMT_NONE
    }
}
