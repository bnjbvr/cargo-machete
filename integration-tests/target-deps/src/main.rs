fn main() {
    log::info!("main [dependencies]");
    log_once::info_once!("[target.'cfg(unix)'.dependencies]");
}
