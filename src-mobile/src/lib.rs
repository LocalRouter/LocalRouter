//! LocalRouter for Android and iOS: the entry points that the native projects
//! in `gen/` call. The app itself is `localrouter::mobile`.
//!
//! Empty for other systems, where the workspace is checked too.
#![cfg(any(target_os = "android", target_os = "ios"))]

/// The app's configuration and frontend. In one place, because every use of
/// the macro embeds all of it.
fn context() -> tauri::Context {
    tauri::generate_context!()
}

#[tauri::mobile_entry_point]
fn run() {
    localrouter::mobile::run(context());
}

/// Called by `ServerService.kt`, in the process of the built-in server.
#[cfg(target_os = "android")]
mod server {
    use jni::objects::JClass;
    use jni::JNIEnv;
    use localrouter::background;

    /// Runs the server until it is asked to stop.
    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_ServerService_serve(_env: JNIEnv, _class: JClass) {
        // The reason of a failure is in the log, where the app reads it.
        let _ = background::run(super::context());
    }

    /// Asks the server to stop. Returns when it does.
    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_ServerService_requestStop(
        _env: JNIEnv,
        _class: JClass,
    ) {
        let _ = background::request_stop();
    }
}
