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

/// Called by `WatchService.kt`, in the process that watches the servers.
#[cfg(target_os = "android")]
mod watch {
    use std::sync::{Arc, OnceLock};

    use jni::objects::{GlobalRef, JClass, JString};
    use jni::sys::jboolean;
    use jni::{JNIEnv, JavaVM};
    use localrouter::watch::{Board, Message, Watcher};

    static WATCHER: OnceLock<(tokio::runtime::Runtime, Arc<Watcher>)> = OnceLock::new();

    /// `WatchService`, which shows the notifications.
    struct Notifications {
        vm: JavaVM,
        service: GlobalRef,
    }

    impl Board for Notifications {
        fn show(&self, message: Message) {
            if let Err(e) = self.tell(&message) {
                tracing::error!("A notification is not shown: {e}");
            }
        }
    }

    impl Notifications {
        fn tell(&self, message: &Message) -> Result<(), Box<dyn std::error::Error>> {
            let json = serde_json::to_string(message)?;
            let mut env = self.vm.attach_current_thread()?;
            let json = env.new_string(json)?;
            let service: &JClass = self.service.as_obj().into();
            let shown =
                env.call_static_method(service, "show", "(Ljava/lang/String;)V", &[(&json).into()]);
            if shown.is_err() {
                // Left pending it would end the process.
                env.exception_describe()?;
                env.exception_clear()?;
            }
            shown?;
            Ok(())
        }
    }

    /// Prepares the rest; watches nothing until `reload`.
    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_WatchService_watch(env: JNIEnv, class: JClass) {
        WATCHER.get_or_init(|| {
            localrouter::watch::init_logging();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("the process can start a thread");
            let notifications = Notifications {
                vm: env.get_java_vm().expect("a Java method called"),
                service: env.new_global_ref(class).expect("the class exists"),
            };
            let watcher = Watcher::saved(runtime.handle().clone(), Box::new(notifications));
            (runtime, watcher)
        });
    }

    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_WatchService_reload(_env: JNIEnv, _class: JClass) {
        if let Some((runtime, watcher)) = WATCHER.get() {
            let watcher = watcher.clone();
            runtime.spawn(async move { watcher.refresh() });
        }
    }

    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_WatchService_retry(
        _env: JNIEnv,
        _class: JClass,
        anew: jboolean,
    ) {
        if let Some((_, watcher)) = WATCHER.get() {
            watcher.retry(anew != 0);
        }
    }

    #[no_mangle]
    extern "system" fn Java_ai_localrouter_app_WatchService_answer(
        mut env: JNIEnv,
        _class: JClass,
        server: JString,
        kind: JString,
        request: JString,
        action: JString,
    ) {
        let Some((runtime, watcher)) = WATCHER.get() else {
            return;
        };
        let texts =
            [server, kind, request, action].map(|text| env.get_string(&text).map(String::from));
        let [Ok(server), Ok(kind), Ok(request), Ok(action)] = texts else {
            return;
        };
        let Ok(kind) = serde_json::from_value(kind.into()) else {
            return;
        };
        let watcher = watcher.clone();
        runtime.spawn(async move { watcher.answer(&server, kind, &request, &action).await });
    }
}
