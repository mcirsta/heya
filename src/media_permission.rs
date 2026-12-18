//! Asks macOS for the microphone and camera before a device helper starts.
//! Heya's deadlines for silent devices would otherwise run out while the user
//! is still reading the question. Other systems have nothing to ask here.
use crate::voice_recorder::Input;

// Only macOS refuses a device here, so only it constructs one.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Microphone,
    Camera,
}

/// Returns at once when macOS already knows the answer, and otherwise waits for
/// the user without a limit; drop the future to cancel. `Err` names a device
/// that was refused.
pub async fn request(input: Input, camera: bool) -> Result<(), Device> {
    if !matches!(input, Input::Microphone) {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    for device in [Device::Microphone, Device::Camera] {
        if device == Device::Camera && !camera {
            continue;
        }
        let started = std::time::Instant::now();
        let granted = native::ask(device).await;
        crate::startup::note(
            "media_permission",
            &format!(
                "device={device:?} allowed={granted} waited_ms={}",
                started.elapsed().as_millis()
            ),
        );
        if !granted {
            return Err(device);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = camera;
    Ok(())
}

#[cfg(target_os = "macos")]
mod native {
    // SAFETY: the context is a boxed sender, reclaimed by the one answer that
    // the bridge always gives, on any thread.
    #![allow(unsafe_code)]
    use super::Device;
    use std::ffi::c_void;
    use tokio::sync::oneshot;

    unsafe extern "C" {
        fn heya_media_permission(
            camera: bool,
            context: *mut c_void,
            answered: extern "C" fn(*mut c_void, bool),
        );
    }
    extern "C" fn answered(context: *mut c_void, granted: bool) {
        let sender = unsafe { Box::from_raw(context.cast::<oneshot::Sender<bool>>()) };
        // The call or recording may have been cancelled meanwhile.
        let _ = sender.send(granted);
    }
    pub async fn ask(device: Device) -> bool {
        let (sender, answer) = oneshot::channel::<bool>();
        unsafe {
            heya_media_permission(
                device == Device::Camera,
                Box::into_raw(Box::new(sender)).cast(),
                answered,
            );
        }
        answer.await.unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn synthetic_devices_never_ask_for_permission() {
        for input in [Input::Synthetic, Input::Unavailable, Input::Stalled] {
            assert_eq!(request(input, true).await, Ok(()));
        }
    }
    /// A test executable has no usage descriptions: macOS would end a process
    /// that asked, so the bridge must leave the refusal to the device helper.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn processes_without_usage_descriptions_do_not_ask() {
        assert_eq!(request(Input::Microphone, true).await, Ok(()));
    }
}
