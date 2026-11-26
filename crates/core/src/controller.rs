/// Index into `Config::cameras`.
pub type CameraId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Grid,
    Fullscreen(CameraId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    ShowCamera(CameraId),
    ShowGrid,
    CameraStatus { camera: CameraId, online: bool },
}
