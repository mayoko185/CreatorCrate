use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gtk::gdk::{self, prelude::DisplayExtManual};
use gtk::prelude::WidgetExt;
use gtk::{DragResult, TargetEntry, TargetFlags, TargetList};
use webkit2gtk::WebView;
use webkit2gtk::glib;
use webkit2gtk::glib::translate::ToGlibPtr;

use super::gesture::Gesture;
use super::{DragOutcome, InvalidSelection, ValidatedFiles, uri_list};

const PRIMARY_BUTTON: u32 = 1;

/// Starts drags from one WebView. Clones refer to the same WebView.
///
/// Knows the files by the identifiers of the caller, who looks them up when a drag starts.
#[derive(Clone, Default)]
pub struct DragSource(Arc<Mutex<Gesture<Vec<u64>>>>);

/// Exists until GTK reports the end of the drag, because the target may ask for the files at
/// any time until then.
struct Drag {
    context: gdk::DragContext,
    uris: String,
    dropped: bool,
    failure: Option<DragResult>,
}

impl DragSource {
    /// Has to be told about every press of the primary button in the page, in which `press`
    /// counts up. `files` are what it would drag, or `None` if it wasn't on a file.
    ///
    /// May be called on any thread. The files are only checked when a drag starts.
    pub fn arm(&self, press: u64, files: Option<Vec<u64>>) {
        self.0.lock().unwrap().arm(press, files);
    }

    /// Must run once, on the main thread. Both functions are called there: `check` right before
    /// files are dragged, and `finished` for every drag.
    pub fn attach(
        &self,
        view: &WebView,
        check: impl Fn(&[u64]) -> Result<ValidatedFiles, InvalidSelection> + 'static,
        finished: impl Fn(DragOutcome) + 'static,
    ) {
        let drag: Rc<RefCell<Option<Drag>>> = Rc::default();
        let finished = Rc::new(finished);
        // A copy, because WebKitGTK has to hear of its release. See `release`.
        let pressed: Rc<RefCell<Option<gdk::EventButton>>> = Rc::default();

        // These run before WebKitGTK's own handling. Except for the movement that starts a
        // drag, the page still receives everything.
        let gesture = self.0.clone();
        let latest = pressed.clone();
        view.connect_button_press_event(move |_, event| {
            let mut gesture = gesture.lock().unwrap();
            match event.event_type() {
                gdk::EventType::ButtonPress if event.button() == PRIMARY_BUTTON => {
                    let (x, y) = event.position();
                    gesture.pressed(x, y);
                    latest.replace(Some(event.clone()));
                }
                // GTK reports double clicks in addition to the presses they consist of.
                gdk::EventType::ButtonPress => gesture.ended(),
                _ => {}
            }
            glib::Propagation::Proceed
        });

        let gesture = self.0.clone();
        view.connect_button_release_event(move |_, event| {
            if event.button() == PRIMARY_BUTTON {
                gesture.lock().unwrap().ended();
            }
            glib::Propagation::Proceed
        });

        let gesture = self.0.clone();
        let started = drag.clone();
        let report = finished.clone();
        view.connect_motion_notify_event(move |view, event| {
            let (x, y) = event.position();
            let start = {
                let mut gesture = gesture.lock().unwrap();
                if !event.state().contains(gdk::ModifierType::BUTTON1_MASK) {
                    // The release went to another window.
                    gesture.ended();
                }
                gesture.moved(|from_x, from_y| {
                    view.drag_check_threshold(from_x as i32, from_y as i32, x as i32, y as i32)
                })
            };
            let Some((files, from_x, from_y)) = start else {
                return glib::Propagation::Proceed;
            };
            match begin(view, event, check(&files), from_x as i32, from_y as i32) {
                Ok(drag) => {
                    // The drag owns the context, so a strong reference would keep both forever
                    // if the window is destroyed before the drag has ended.
                    let performed = Rc::downgrade(&started);
                    drag.context.connect_drop_performed(move |context, _| {
                        if let Some(drag) = performed.upgrade() {
                            with_drag(&drag, context, |drag| drag.dropped = true);
                        }
                    });
                    started.replace(Some(drag));
                    if let Some(press) = pressed.take() {
                        release(view, &press);
                    }
                }
                Err(outcome) => report(outcome),
            }
            glib::Propagation::Stop
        });

        // WebKitGTK drags content of its pages from this same widget, with other contexts.
        let offered = drag.clone();
        view.connect_drag_data_get(move |_, context, selection, _, _| {
            with_drag(&offered, context, |drag| {
                selection.set(&selection.target(), 8, drag.uris.as_bytes());
            });
        });

        let failed = drag.clone();
        view.connect_drag_failed(move |_, context, result| {
            // Leaves out the animation that would hold up the end of the drag.
            with_drag(&failed, context, |drag| drag.failure = Some(result))
                .map_or(glib::Propagation::Proceed, |()| glib::Propagation::Stop)
        });

        view.connect_drag_end(move |view, context| {
            let ended = drag.borrow_mut().take_if(|drag| drag.context == *context);
            if let Some(ended) = ended {
                let wayland = view.display().backend().is_wayland();
                // GDK only tells on X11 whether the target has succeeded.
                let copied = context.selected_action().contains(gdk::DragAction::COPY)
                    && (wayland || context.drag_drop_succeeded());
                let outcome = classify(ended.failure, copied, ended.dropped, wayland);
                finished(outcome);
            }
        });
    }
}

fn with_drag<T>(
    drag: &RefCell<Option<Drag>>,
    context: &gdk::DragContext,
    action: impl FnOnce(&mut Drag) -> T,
) -> Option<T> {
    drag.borrow_mut()
        .as_mut()
        .filter(|drag| drag.context == *context)
        .map(action)
}

/// `event` is the live movement, whose implicit grab Wayland and X11 need for the drag. This
/// is why checking the files has to happen here, although it may take a moment.
fn begin(
    view: &WebView,
    event: &gdk::EventMotion,
    files: Result<ValidatedFiles, InvalidSelection>,
    x: i32,
    y: i32,
) -> Result<Drag, DragOutcome> {
    let uris = uri_list(&files.map_err(DragOutcome::ValidationFailed)?.0);
    let targets = TargetList::new(&[TargetEntry::new("text/uri-list", TargetFlags::empty(), 0)]);
    let context = view.drag_begin_with_coordinates(
        &targets,
        gdk::DragAction::COPY,
        PRIMARY_BUTTON as i32,
        Some(event),
        x,
        y,
    );
    match context {
        Some(context) => Ok(Drag {
            context,
            uris,
            dropped: false,
            failure: None,
        }),
        None => Err(DragOutcome::Failed("The desktop didn’t let the drag start.".into())),
    }
}

/// Tells WebKitGTK that the button is up. During a drag GTK receives the real release, and
/// the page would otherwise believe that the button is still down.
///
/// It happens outside of the page, so that it doesn't count as a click on the file.
fn release(view: &WebView, press: &gdk::EventButton) {
    let event: gdk::Event = (**press).clone();
    let raw: *const gdk::ffi::GdkEvent = event.to_glib_none().0;
    // SAFETY: `event` is a copy that nothing else refers to. Presses and releases have the
    // same structure.
    unsafe {
        let button = raw.cast_mut().cast::<gdk::ffi::GdkEventButton>();
        (*button).type_ = gdk::ffi::GDK_BUTTON_RELEASE;
        (*button).x = -1.0;
        (*button).y = -1.0;
    }
    view.event(&event);
}

fn classify(
    failure: Option<DragResult>,
    copied: bool,
    dropped: bool,
    wayland: bool,
) -> DragOutcome {
    match failure {
        None if copied => DragOutcome::Copied,
        None | Some(DragResult::NoTarget) => DragOutcome::Rejected,
        Some(DragResult::UserCancelled) => DragOutcome::Cancelled,
        // On Wayland GDK reports every drag without a result like this. Compositors only tell
        // about a drop if the target had accepted the files, so usually nobody knows whether
        // the user cancelled the drag or released the files over nothing.
        Some(DragResult::Error) if wayland => {
            if dropped {
                DragOutcome::Rejected
            } else {
                DragOutcome::Cancelled
            }
        }
        Some(result) => DragOutcome::Failed(match result {
            DragResult::TimeoutExpired => "The target didn’t answer in time.".into(),
            DragResult::GrabBroken => "Another window took over the pointer.".into(),
            _ => "The desktop reported an error.".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_told_apart() {
        use DragOutcome::*;
        for (failure, copied, dropped, wayland, expected) in [
            (None, true, true, false, Copied),
            (None, true, true, true, Copied),
            (None, false, true, false, Rejected),
            (Some(DragResult::NoTarget), true, false, false, Rejected),
            (Some(DragResult::UserCancelled), true, false, false, Cancelled),
            (Some(DragResult::Error), false, true, true, Rejected),
            (Some(DragResult::Error), true, false, true, Cancelled),
        ] {
            assert_eq!(classify(failure, copied, dropped, wayland), expected);
        }
        for failure in [
            DragResult::Error,
            DragResult::TimeoutExpired,
            DragResult::GrabBroken,
        ] {
            assert!(matches!(
                classify(Some(failure), true, true, false),
                Failed(_)
            ));
        }
    }
}
