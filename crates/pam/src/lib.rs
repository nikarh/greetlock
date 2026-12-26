//! Asking PAM whether somebody is who they say they are.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null_mut;

use greetlock_secret::Secret;

const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_REFRESH_CRED: c_int = 0x10;
/// From `_pam_types.h`: the most messages one conversation may have
const PAM_MAX_NUM_MSG: usize = 32;

#[repr(C)]
struct PamMessage {
    style: c_int,
    text: *const c_char,
}

#[repr(C)]
struct PamResponse {
    text: *mut c_char,
    code: c_int,
}

#[repr(C)]
struct PamConv {
    conv:
        extern "C" fn(c_int, *const *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int,
    data: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(
        service: *const c_char,
        user: *const c_char,
        conv: *const PamConv,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_setcred(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
    fn pam_strerror(handle: *mut c_void, error: c_int) -> *const c_char;
}

/// What PAM's modules ask and say on the way.
pub trait Conversation {
    /// None ends it.
    fn ask(&mut self, question: String) -> Option<Secret>;
    fn info(&mut self, text: String);
    fn error(&mut self, text: String);
}

/// Checks who `user` is, by the rules in `/etc/pam.d` for the service. The error is what to tell them.
pub fn authenticate(
    service: &str,
    user: &str,
    mut conversation: &mut dyn Conversation,
) -> Result<(), String> {
    let (Ok(service), Ok(user)) = (CString::new(service), CString::new(user)) else {
        return Err("Authentication failed".into());
    };
    let conv = PamConv {
        conv: converse,
        data: (&raw mut conversation).cast(),
    };
    let mut handle = null_mut();
    // SAFETY: the strings and conv outlive the handle, which pam_end closes below. The conversation is only used
    // through conv while one of these calls runs.
    unsafe {
        let status = pam_start(
            service.as_ptr(),
            user.as_ptr(),
            &raw const conv,
            &raw mut handle,
        );
        if status != PAM_SUCCESS || handle.is_null() {
            return Err("PAM doesn't start".into());
        }
        let status = pam_authenticate(handle, 0);
        let result = if status == PAM_SUCCESS {
            // For tickets that expire, such as Kerberos'. The password was right, whatever comes of this
            pam_setcred(handle, PAM_REFRESH_CRED);
            Ok(())
        } else {
            let text = pam_strerror(handle, status);
            Err(if text.is_null() {
                "Authentication failed".into()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            })
        };
        pam_end(handle, status);
        result
    }
}

/// Called by PAM's modules with their questions.
extern "C" fn converse(
    count: c_int,
    messages: *const *const PamMessage,
    responses: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int {
    let Ok(count) = usize::try_from(count) else {
        return PAM_CONV_ERR;
    };
    if count == 0
        || count > PAM_MAX_NUM_MSG
        || messages.is_null()
        || responses.is_null()
        || data.is_null()
    {
        return PAM_CONV_ERR;
    }
    // SAFETY: data is the reference given to pam_start by `authenticate`, which waits for this call and doesn't
    // touch it meanwhile.
    let conversation = unsafe { &mut *data.cast::<&mut dyn Conversation>() };
    // SAFETY: calloc returns zeroed memory for all of the answers, which are valid when zeroed. PAM frees it with free().
    let answers = unsafe { libc::calloc(count, size_of::<PamResponse>()) }.cast::<PamResponse>();
    if answers.is_null() {
        return PAM_BUF_ERR;
    }

    for i in 0..count {
        // SAFETY: on Linux messages is an array of `count` pointers to messages with a string that ends with zero.
        let (style, text) = unsafe {
            let message = &**messages.add(i);
            let text = if message.text.is_null() {
                c""
            } else {
                CStr::from_ptr(message.text)
            };
            (message.style, text.to_string_lossy().trim().to_owned())
        };
        match style {
            PAM_PROMPT_ECHO_OFF | PAM_PROMPT_ECHO_ON => {
                let copy = conversation
                    .ask(text)
                    .map_or(null_mut(), |answer| copy_for_pam(&answer));
                if copy.is_null() {
                    // SAFETY: the answers up to this one are strings of ours or null, and nobody else has them yet.
                    unsafe { free_answers(answers, i) };
                    return PAM_CONV_ERR;
                }
                // SAFETY: i is within the array from above.
                unsafe { (*answers.add(i)).text = copy };
            }
            PAM_ERROR_MSG => conversation.error(text),
            PAM_TEXT_INFO => conversation.info(text),
            _ => {}
        }
    }
    // SAFETY: checked for null above, PAM takes the array over.
    unsafe { *responses = answers };
    PAM_SUCCESS
}

/// The modules wipe and free it, as they own the answers.
fn copy_for_pam(answer: &Secret) -> *mut c_char {
    let bytes = answer.bytes();
    if bytes.contains(&0) {
        return null_mut();
    }
    // SAFETY: calloc returns one byte more than what is copied, which stays zero and ends the string.
    unsafe {
        let copy = libc::calloc(bytes.len() + 1, 1).cast::<u8>();
        if !copy.is_null() {
            copy.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
        copy.cast()
    }
}

/// SAFETY: the first `count` answers must be null or strings from `copy_for_pam`, all of it unused from here on.
unsafe fn free_answers(answers: *mut PamResponse, count: usize) {
    for i in 0..count {
        // SAFETY: as the caller promises.
        unsafe {
            let text = (*answers.add(i)).text;
            if !text.is_null() {
                libc::explicit_bzero(text.cast(), libc::strlen(text));
                libc::free(text.cast());
            }
        }
    }
    // SAFETY: allocated with calloc.
    unsafe { libc::free(answers.cast()) };
}
