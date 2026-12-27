//! The login screen's side of greetd, which checks the password with PAM and starts the session. This only passes on
//! what was typed: <https://man.sr.ht/~kennylevinsen/greetd/>.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;

use greetlock_secret::Secret;
use serde::{Deserialize, Serialize};

use super::Event;
use crate::mailbox::Mailbox;

const MAX_ANSWER: u32 = 1 << 20;

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)] // They are the protocol's
enum Request<'a> {
    CreateSession {
        username: &'a str,
    },
    StartSession {
        cmd: &'a [String],
        env: &'a [String],
    },
    CancelSession,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Success,
    Error {
        error_type: String,
        description: String,
    },
    AuthMessage {
        auth_message_type: String,
        auth_message: String,
    },
}

/// Whom to log in and what to start.
#[derive(Debug, Clone)]
pub struct Login {
    pub user: String,
    pub command: Vec<String>,
    pub environment: Vec<String>,
}

/// What to do once the password was right.
pub enum Outcome {
    StartSession,
    /// The user already has a session on this machine: it is shown instead
    Existing,
}

enum Input {
    Login(Login, Secret),
    Answer(Secret),
}

pub struct Greetd {
    input: mpsc::Sender<Input>,
}

impl Greetd {
    /// `authenticated` runs when the password was right, before the session starts, and can still replace it.
    pub fn start<M: Send + 'static>(
        mailbox: Mailbox<M>,
        message: fn(Event) -> M,
        authenticated: fn(&str) -> Outcome,
    ) -> Self {
        let (input, received) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(input) = received.recv() {
                // An answer to a question from before the login was given up
                let Input::Login(login, secret) = input else {
                    continue;
                };
                let say = |event| mailbox.send(message(event));
                let event = match log_in(&login, secret, &received, &say, authenticated) {
                    Ok(event) => event,
                    Err(error) => {
                        tracing::error!("greetd: {error}");
                        Event::Failure("greetd doesn't answer".into())
                    }
                };
                say(event);
            }
        });
        Self { input }
    }

    pub fn log_in(&self, login: Login, secret: Secret) {
        let _ = self.input.send(Input::Login(login, secret));
    }

    pub fn answer(&self, secret: Secret) {
        let _ = self.input.send(Input::Answer(secret));
    }
}

fn log_in(
    login: &Login,
    typed: Secret,
    input: &mpsc::Receiver<Input>,
    say: &dyn Fn(Event),
    authenticated: fn(&str) -> Outcome,
) -> io::Result<Event> {
    let path =
        std::env::var_os("GREETD_SOCK").ok_or_else(|| io::Error::other("GREETD_SOCK isn't set"))?;
    let mut greetd = UnixStream::connect(path)?;
    let mut typed = Some(typed);
    let mut said = String::new();

    let mut response = request(
        &mut greetd,
        &Request::CreateSession {
            username: &login.user,
        },
    )?;
    while let Response::AuthMessage {
        auth_message_type,
        auth_message,
    } = response
    {
        let text = auth_message.trim().to_owned();
        response = match auth_message_type.as_str() {
            "secret" | "visible" => {
                let secret = if let Some(typed) = typed.take() {
                    typed
                } else {
                    say(Event::Prompt(text));
                    match input.recv() {
                        Ok(Input::Answer(secret)) => secret,
                        _ => return Err(io::Error::other("no answer")),
                    }
                };
                answer(&mut greetd, Some(secret))?
            }
            kind => {
                // Such as that the account is locked for a while. More useful than that the password was wrong
                said.clone_from(&text);
                say(if kind == "error" {
                    Event::Error(text)
                } else {
                    Event::Info(text)
                });
                answer(&mut greetd, None)?
            }
        };
    }

    if response == Response::Success {
        if let Outcome::Existing = authenticated(&login.user) {
            request(&mut greetd, &Request::CancelSession)?;
            return Ok(Event::Switched);
        }
        response = request(
            &mut greetd,
            &Request::StartSession {
                cmd: &login.command,
                env: &login.environment,
            },
        )?;
    }
    Ok(match response {
        Response::Success => Event::Success,
        Response::Error {
            error_type,
            description,
        } => {
            tracing::info!("greetd: {error_type}: {description}");
            // Otherwise the next attempt isn't possible
            request(&mut greetd, &Request::CancelSession)?;
            Event::Failure(match error_type.as_str() {
                _ if !said.is_empty() => said,
                "auth_error" => "Authentication failed".into(),
                _ => description,
            })
        }
        Response::AuthMessage { .. } => Event::Failure("greetd asks after the login".into()),
    })
}

fn request(greetd: &mut UnixStream, request: &Request) -> io::Result<Response> {
    send(greetd, &serde_json::to_vec(request)?)?;
    receive(greetd)
}

/// Written by hand: a serializer would leave copies of the password in memory. Checking it can take long, and none is
/// left here meanwhile.
fn answer(greetd: &mut UnixStream, secret: Option<Secret>) -> io::Result<Response> {
    let mut json = Secret::new();
    let mut fits = json.extend(br#"{"type":"post_auth_message_response""#);
    if let Some(secret) = &secret {
        fits &= json.extend(br#","response":""#);
        for byte in secret.bytes() {
            fits &= match byte {
                b'"' | b'\\' => json.extend(&[b'\\', *byte]),
                // Control characters can't be typed
                0..0x20 => false,
                _ => json.extend(&[*byte]),
            };
        }
        fits &= json.extend(b"\"");
    }
    fits &= json.extend(b"}");
    if !fits {
        return Err(io::Error::other("the answer is too long"));
    }
    drop(secret);
    send(greetd, json.bytes())?;
    drop(json);
    receive(greetd)
}

fn send(greetd: &mut UnixStream, json: &[u8]) -> io::Result<()> {
    greetd.write_all(
        &u32::try_from(json.len())
            .map_err(io::Error::other)?
            .to_ne_bytes(),
    )?;
    greetd.write_all(json)
}

fn receive(greetd: &mut UnixStream) -> io::Result<Response> {
    let mut len = [0; 4];
    greetd.read_exact(&mut len)?;
    let len = u32::from_ne_bytes(len);
    if len > MAX_ANSWER {
        return Err(io::Error::other("the answer of greetd is too long"));
    }
    let mut response = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    greetd.read_exact(&mut response)?;
    Ok(serde_json::from_slice(&response)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `ask` against a greetd that expects these requests and gives these responses.
    fn with_greetd<T>(script: &[(&str, &str)], ask: impl FnOnce(&mut UnixStream) -> T) -> T {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                for (expected, response) in script {
                    let mut len = [0; 4];
                    theirs.read_exact(&mut len).unwrap();
                    let mut request = vec![0; u32::from_ne_bytes(len) as usize];
                    theirs.read_exact(&mut request).unwrap();
                    let json =
                        |text: &[u8]| serde_json::from_slice::<serde_json::Value>(text).unwrap();
                    assert_eq!(json(&request), json(expected.as_bytes()));
                    theirs
                        .write_all(&u32::try_from(response.len()).unwrap().to_ne_bytes())
                        .unwrap();
                    theirs.write_all(response.as_bytes()).unwrap();
                }
            });
            ask(&mut ours)
        })
    }

    #[test]
    fn passwords_are_valid_json() {
        let mut secret = Secret::new();
        assert!(secret.extend("a\"b\\ü".as_bytes()));
        let script = [(
            r#"{"type":"post_auth_message_response","response":"a\"b\\ü"}"#,
            r#"{"type":"error","error_type":"auth_error","description":"no"}"#,
        )];
        let response = with_greetd(&script, |greetd| answer(greetd, Some(secret)).unwrap());
        assert_eq!(
            response,
            Response::Error {
                error_type: "auth_error".into(),
                description: "no".into()
            }
        );
    }

    #[test]
    fn info_is_answered_without_a_response() {
        let script = [(
            r#"{"type":"post_auth_message_response"}"#,
            r#"{"type":"success"}"#,
        )];
        assert_eq!(
            with_greetd(&script, |greetd| answer(greetd, None).unwrap()),
            Response::Success
        );
    }

    #[test]
    fn requests() {
        let script = [
            (
                r#"{"type":"create_session","username":"a\"b"}"#,
                r#"{"type":"success"}"#,
            ),
            (
                r#"{"type":"start_session","cmd":["sway"],"env":["A=b"]}"#,
                r#"{"type":"success"}"#,
            ),
            (r#"{"type":"cancel_session"}"#, r#"{"type":"success"}"#),
        ];
        with_greetd(&script, |greetd| {
            request(greetd, &Request::CreateSession { username: "a\"b" }).unwrap();
            request(
                greetd,
                &Request::StartSession {
                    cmd: &["sway".into()],
                    env: &["A=b".into()],
                },
            )
            .unwrap();
            request(greetd, &Request::CancelSession).unwrap();
        });
    }
}
