#![allow(unsafe_code)]
//! The notification center's delegate: shows notifications while the app is in front, and
//! reports clicks on them.

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::NSObject;
use objc2_user_notifications::{
    UNNotification, UNNotificationPresentationOptions, UNNotificationResponse,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

use super::{NotificationId, Signal, Signals};

/// What `actionIdentifier` says when the notification itself was clicked.
const DEFAULT_ACTION: &str = "com.apple.UNNotificationDefaultActionIdentifier";

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = Signals]
    struct ClickDelegate;

    unsafe impl NSObjectProtocol for ClickDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for ClickDelegate {
        /// Show notifications while the app is in front too, as other platforms do. macOS
        /// otherwise only lists them in Notification Center, with no banner and no sound.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion: &block2::DynBlock<dyn Fn()>,
        ) {
            if response.actionIdentifier().to_string() == DEFAULT_ACTION {
                let identifier = response.notification().request().identifier().to_string();
                if let Some(id) = parse_identifier(&identifier) {
                    (self.ivars())(Signal::Clicked(id, None));
                }
            }
            completion.call(());
        }
    }
);

/// The identifier a notification was posted with, made by `identifier_for`.
pub(super) fn identifier_for(id: NotificationId) -> String {
    format!("tui-lipan-{}", id.0)
}

fn parse_identifier(identifier: &str) -> Option<NotificationId> {
    identifier
        .strip_prefix("tui-lipan-")?
        .parse()
        .ok()
        .map(NotificationId)
}

/// Report clicks on this app's notifications through `signals` from now on. The app must have a
/// bundle: the notification center is not there without one.
pub(super) fn listen(center: &UNUserNotificationCenter, signals: Signals) {
    let delegate = ClickDelegate::alloc().set_ivars(signals);
    // SAFETY: NSObject initializes the allocated subclass.
    let delegate: Retained<ClickDelegate> = unsafe { msg_send![super(delegate), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The center holds its delegate weakly: keep it for as long as the process runs.
    std::mem::forget(delegate);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clicked_notification_is_found_by_the_identifier_it_was_posted_with() {
        let id = NotificationId(42);
        assert_eq!(parse_identifier(&identifier_for(id)), Some(id));
        assert_eq!(parse_identifier("someone-else-42"), None);
    }
}
