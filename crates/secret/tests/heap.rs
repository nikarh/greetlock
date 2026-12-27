//! What is typed must not go through the heap on its way to a secret: whatever is freed there stays until something else
//! happens to need the place. Without the test harness, which has threads that need memory too.
#![allow(unsafe_code, clippy::unwrap_used)]

use std::alloc::{GlobalAlloc, Layout as Size, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use greetlock_keys::{Key, Keys, Layout};

/// Of the places that keys fit in. Those for names of modifiers, which are only bytes, are none.
static COUNT: AtomicUsize = AtomicUsize::new(0);

struct Counted;

// SAFETY: only passes everything on.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, size: Size) -> *mut u8 {
        let fits = usize::from(size.align() == align_of::<Key>());
        COUNT.fetch_add(fits, Ordering::Relaxed);
        // SAFETY: the caller sees to the rest.
        unsafe { System.alloc(size) }
    }

    unsafe fn dealloc(&self, at: *mut u8, size: Size) {
        // SAFETY: it came from there.
        unsafe { System.dealloc(at, size) }
    }
}

#[global_allocator]
static HEAP: Counted = Counted;

fn main() {
    let mut keys = Keys::with_compose(None);
    assert!(keys.set_keymap(greetlock_keys::compile(&Layout::default()).unwrap()));
    // The library may get something ready the first time
    let _ = keys.press(30);
    let before = COUNT.load(Ordering::Relaxed);
    let pressed = [30, 48].map(|code| keys.press(code));
    let used = COUNT.load(Ordering::Relaxed) - before;
    let first = pressed.map(|keys| keys.first().copied());
    assert_eq!(first, ['a', 'b'].map(|c| Some(Key::Character(c))));
    assert_eq!(used, 0, "keys went through the heap");
}
