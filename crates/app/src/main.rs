fn main() {
    gstreamer::init().expect("failed to initialise GStreamer");
    println!("{}", gstreamer::version_string());
}
