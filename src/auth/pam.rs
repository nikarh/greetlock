//! PAM, in a process of its own.
//!
//! Its modules run arbitrary code, may block for seconds and may crash. There they can't stop the lock screen from
//! drawing, nor see its memory. The process is forked before there are any threads, and gets the typed password over a
//! socket pair, one message per answer.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::ptr::null_mut;

use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType};

use super::{Event, MAX_MESSAGE};
use crate::secret::Secret;
use crate::sys::{self, Fork};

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

/// The end of the lock screen.
pub struct Pam {
    socket: OwnedFd,
}

impl Pam {
    /// Forks, so there must be no other threads yet.
    pub fn start(service: &str, user: &str) -> io::Result<Self> {
        let service = usable_service(service);
        let (ours, theirs) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        match sys::fork()? {
            Fork::Parent(_) => Ok(Self { socket: ours }),
            Fork::Child => {
                sys::die_with_parent();
                drop(ours);
                serve(&theirs, service, user);
                std::process::exit(0);
            }
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }

    /// Starts checking, or answers what PAM asked.
    pub fn answer(&self, secret: &Secret) -> io::Result<()> {
        send_secret(&self.socket, secret)
    }

    /// What PAM says next. Call it when the socket is readable. An error means that the process is gone.
    pub fn event(&self) -> io::Result<Event> {
        let mut buffer = [0; MAX_MESSAGE];
        let (len, _) = rustix::net::recv(&self.socket, &mut buffer, RecvFlags::empty())?;
        let message = buffer.get(..len).unwrap_or_default();
        Event::decode(message).ok_or_else(|| io::Error::other("the process of PAM is gone"))
    }
}

/// Without a file for the service PAM uses `other`, which lets nobody in: the user would be locked out.
fn usable_service(service: &str) -> &str {
    let exists = |name: &str| {
        !name.contains('/')
            && ["/etc/pam.d", "/usr/lib/pam.d"]
                .iter()
                .any(|dir| Path::new(dir).join(name).exists())
    };
    if exists(service) {
        return service;
    }
    tracing::warn!("no PAM service {service:?}, using login");
    "login"
}

/// Never empty, an empty message would look like the end.
fn send_secret(socket: &OwnedFd, secret: &Secret) -> io::Result<()> {
    let mut message = Secret::new()?;
    message.extend(b"A");
    message.extend(secret.bytes());
    rustix::net::send(socket, message.bytes(), SendFlags::NOSIGNAL)?;
    Ok(())
}

fn receive_secret(socket: &OwnedFd) -> Option<Secret> {
    let mut buffer = [0; Secret::MAX_TYPED + 1];
    let received = loop {
        match rustix::net::recv(socket, &mut buffer, RecvFlags::empty()) {
            Err(rustix::io::Errno::INTR) => {}
            result => break result,
        }
    };
    let mut secret = Secret::new().ok()?;
    let complete = match received {
        Ok((len, _)) if len > 0 => secret.extend(buffer.get(1..len)?),
        _ => false,
    };
    zeroize::Zeroize::zeroize(&mut buffer[..]);
    complete.then_some(secret)
}

struct Conversation<'a> {
    socket: &'a OwnedFd,
    /// What was typed before PAM asked. Answers its first question
    typed: Option<Secret>,
    gone: bool,
}

impl Conversation<'_> {
    fn say(&mut self, event: &Event) {
        if rustix::net::send(self.socket, &event.encode(), SendFlags::NOSIGNAL).is_err() {
            self.gone = true;
        }
    }

    fn ask(&mut self, question: String) -> Option<Secret> {
        if let Some(typed) = self.typed.take() {
            return Some(typed);
        }
        self.say(&Event::Prompt(question));
        let answer = receive_secret(self.socket);
        self.gone |= answer.is_none();
        answer
    }
}

fn serve(socket: &OwnedFd, service: &str, user: &str) {
    let (Ok(service), Ok(user)) = (CString::new(service), CString::new(user)) else {
        return;
    };
    while let Some(secret) = receive_secret(socket) {
        let mut conversation = Conversation {
            socket,
            typed: Some(secret),
            gone: false,
        };
        let result = authenticate(&service, &user, &mut conversation);
        conversation.say(&result.map_or_else(Event::Failure, |()| Event::Success));
        if conversation.gone {
            return;
        }
    }
}

fn authenticate(
    service: &CStr,
    user: &CStr,
    conversation: &mut Conversation,
) -> Result<(), String> {
    let conv = PamConv {
        conv: converse,
        data: (&raw mut *conversation).cast(),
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
    // SAFETY: data is the conversation given to pam_start by `authenticate`, which waits for this call and doesn't
    // touch it meanwhile.
    let conversation = unsafe { &mut *data.cast::<Conversation>() };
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
            PAM_ERROR_MSG => conversation.say(&Event::Error(text)),
            PAM_TEXT_INFO => conversation.say(&Event::Info(text)),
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
