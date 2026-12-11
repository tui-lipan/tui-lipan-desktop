#![allow(unsafe_code)]

use std::ffi::CStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{
    MainThreadMarker, NSAppleEventDescriptor, NSAppleEventManager, NSNotification,
    NSNotificationCenter, NSObject, NSURL,
};
use winit::event_loop::EventLoopProxy;

use crate::host::LoopEvent;

const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EventLoopProxy<LoopEvent>]
    struct DocumentObserver;

    impl DocumentObserver {
        #[unsafe(method(installOpenHandlers:))]
        fn install_on_launch(&self, _: &NSNotification) {
            self.install_handlers();
        }

        #[unsafe(method(openDocuments:withReplyEvent:))]
        fn open_documents(&self, event: &NSAppleEventDescriptor, _: Option<&NSAppleEventDescriptor>) {
            let Some(items) = event.paramDescriptorForKeyword(DIRECT_OBJECT) else {
                return;
            };
            let paths = (1..=items.numberOfItems())
                .filter_map(|index| items.descriptorAtIndex(index))
                .filter_map(|item| item.fileURLValue())
                .filter_map(|url| local_path(&url))
                .collect::<Vec<_>>();
            self.enqueue(paths);
        }

        #[unsafe(method(openURL:withReplyEvent:))]
        fn open_url(&self, event: &NSAppleEventDescriptor, _: Option<&NSAppleEventDescriptor>) {
            if let Some(path) = event.paramDescriptorForKeyword(DIRECT_OBJECT)
                .and_then(|item| item.stringValue())
                .and_then(|url| NSURL::URLWithString(&url))
                .and_then(|url| local_path(&url))
            {
                self.enqueue(vec![path]);
            }
        }
    }

    unsafe impl NSObjectProtocol for DocumentObserver {}
);

impl DocumentObserver {
    fn install_handlers(&self) {
        let manager = NSAppleEventManager::sharedAppleEventManager();
        // SAFETY: Both selectors have the two Apple event descriptor arguments required by
        // AppKit, and Registration keeps this main-thread target alive until removal.
        unsafe {
            manager.setEventHandler_andSelector_forEventClass_andEventID(
                self,
                sel!(openDocuments:withReplyEvent:),
                CORE_EVENT,
                OPEN_DOCUMENTS,
            );
            manager.setEventHandler_andSelector_forEventClass_andEventID(
                self,
                sel!(openURL:withReplyEvent:),
                GET_URL,
                GET_URL,
            );
        }
    }

    fn enqueue(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            let _ = self.ivars().send_event(LoopEvent::OpenDocuments(paths));
        }
    }
}

pub(crate) struct Registration(Retained<DocumentObserver>);

impl Registration {
    pub(crate) fn new(proxy: EventLoopProxy<LoopEvent>) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        let observer = DocumentObserver::alloc(main).set_ivars(proxy);
        // SAFETY: NSObject initializes the allocated subclass. The notification selector takes
        // a single NSNotification argument and stays registered only while observer lives.
        let observer: Retained<DocumentObserver> = unsafe { msg_send![super(observer), init] };
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &observer,
                sel!(installOpenHandlers:),
                Some(NSApplicationWillFinishLaunchingNotification),
                None,
            );
        }
        Some(Self(observer))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: The observer is alive and is removed on the same thread that registered it.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(&self.0) };
        let manager = NSAppleEventManager::sharedAppleEventManager();
        manager.removeEventHandlerForEventClass_andEventID(CORE_EVENT, OPEN_DOCUMENTS);
        manager.removeEventHandlerForEventClass_andEventID(GET_URL, GET_URL);
    }
}

pub(crate) fn local_path(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL()
        || url.host().is_some_and(|host| {
            let host = host.to_string();
            !host.is_empty() && !host.eq_ignore_ascii_case("localhost")
        })
    {
        return None;
    }
    // SAFETY: NSURL returned a NUL-terminated filesystem representation valid while url lives.
    let bytes = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) }.to_bytes();
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSString;

    #[test]
    fn only_local_file_urls_yield_paths() {
        let parse = |value| local_path(&NSURL::URLWithString(&NSString::from_str(value)).unwrap());
        assert_eq!(
            parse("file:///tmp/one%20two%23three"),
            Some(PathBuf::from("/tmp/one two#three"))
        );
        assert_eq!(parse("file://remote.invalid/tmp/folder"), None);
        assert_eq!(parse("https://example.invalid/tmp/folder"), None);
    }
}
