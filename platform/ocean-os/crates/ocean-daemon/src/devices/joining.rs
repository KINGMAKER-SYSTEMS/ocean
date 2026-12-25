//! How a device gets in: a one-time code, then the owner's yes.
//!
//! There is one joining at a time, and only in memory. It is forgotten when its
//! code would have ended, when a new code is made and when Ocean restarts.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use base64::Engine as _;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::sha256;
use crate::{room_agent_authority::ApiError, room_operator::constant_time_eq};

/// How long a code lasts, and the request made with it.
pub(super) const LIFETIME: Duration = Duration::from_secs(10 * 60);

/// Wrong codes after which one address, or everybody, waits for a new code.
const WRONG_PER_ADDRESS: usize = 5;
const WRONG_IN_ALL: usize = 100;

/// A–Z and 2–9 without I and O: 32 symbols, so five random bits choose one.
const SYMBOLS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Default)]
pub(super) struct Joining {
    attempt: Option<Attempt>,
    /// The address of each wrong code since the last one was made.
    wrong: Vec<IpAddr>,
}

pub(super) struct Attempt {
    code: String,
    /// Whether the code is for a machine. It is then no use to a phone, and a
    /// phone's is none to a machine.
    machine: bool,
    /// The chat the device opens once it is in.
    open: Option<Uuid>,
    ends: Instant,
    /// The same moment for a person. It also tells this code from any other.
    ends_at: DateTime<Utc>,
    /// The device that used the code up.
    request: Option<Request>,
}

impl Attempt {
    /// Whether this is its code, however the letters and the dash were typed.
    fn has_code(&self, typed: &str) -> bool {
        let typed: String = typed.chars().filter(char::is_ascii_alphanumeric).collect();
        constant_time_eq(typed.to_ascii_uppercase().as_bytes(), self.code.as_bytes())
    }
}

/// A device that typed the right code.
#[derive(Clone)]
pub(super) struct Request {
    pub(super) id: String,
    pub(super) secret_sha256: String,
    pub(super) sign_in: String,
    pub(super) label: String,
    /// Only a machine has this.
    pub(super) machine: Option<Asking>,
    number: u8,
    pub(super) answer: Option<Answer>,
}

/// How Ocean would reach the machine that asks. The address is where the request
/// came from; the machine says the rest.
#[derive(Clone)]
pub(super) struct Asking {
    pub(super) address: IpAddr,
    pub(super) user: String,
    pub(super) port: u16,
    pub(super) host_key: String,
    pub(super) own_gate: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Connected,
    Refused,
}

/// What a device gets for the right code. Nothing else ever tells the number:
/// typing it shows that the owner has the device in front of them.
pub(crate) struct Knock {
    pub(crate) id: String,
    pub(crate) number: u8,
    pub(crate) secret: String,
}

impl Joining {
    /// Make a code. It ends whatever joining was under way.
    pub(super) fn start(&mut self, open: Option<Uuid>, now: Instant) -> String {
        let code: String = random::<8>()
            .map(|byte| char::from(SYMBOLS[usize::from(byte % 32)]))
            .iter()
            .collect();
        let shown = format!("{}-{}", &code[..4], &code[4..]);
        *self = Self {
            attempt: Some(Attempt {
                code,
                machine: false,
                open,
                ends: now + LIFETIME,
                ends_at: Utc::now() + LIFETIME,
                request: None,
            }),
            wrong: Vec::new(),
        };
        shown
    }

    /// Make a code for a machine.
    pub(super) fn start_machine(&mut self, now: Instant) -> String {
        let code = self.start(None, now);
        if let Some(attempt) = &mut self.attempt {
            attempt.machine = true;
        }
        code
    }

    /// End the code that ends at `ends_at`, or its waiting request. An answered
    /// request stays, so the device can still ask what the answer was.
    pub(super) fn cancel(&mut self, ends_at: DateTime<Utc>, now: Instant) {
        if self.ends_at(now) == Some(ends_at) {
            self.attempt = None;
        }
    }

    /// The code that this address may try.
    pub(super) fn open_to(
        &mut self,
        address: IpAddr,
        now: Instant,
    ) -> Result<&mut Attempt, ApiError> {
        let from_here = self.wrong.iter().filter(|wrong| **wrong == address);
        if from_here.count() >= WRONG_PER_ADDRESS || self.wrong.len() >= WRONG_IN_ALL {
            return Err(ApiError::forbidden("too_many_tries"));
        }
        self.current(now)
            .filter(|attempt| attempt.request.is_none())
            .ok_or(ApiError::not_found("code_ended"))
    }

    /// Someone at this address may not try at all.
    pub(super) fn count_wrong(&mut self, address: IpAddr) {
        self.wrong.push(address);
    }

    /// The right code is used up and becomes the waiting request.
    pub(super) fn knock(
        &mut self,
        code: &str,
        sign_in: &str,
        address: IpAddr,
        label: &str,
        now: Instant,
    ) -> Result<Knock, ApiError> {
        self.knock_as(code, sign_in, address, label, None, now)
    }

    /// The same for a phone or, with `machine`, for a machine.
    pub(super) fn knock_as(
        &mut self,
        code: &str,
        sign_in: &str,
        address: IpAddr,
        label: &str,
        machine: Option<Asking>,
        now: Instant,
    ) -> Result<Knock, ApiError> {
        let attempt = self.open_to(address, now)?;
        if !attempt.has_code(code) || attempt.machine != machine.is_some() {
            self.count_wrong(address);
            return Err(ApiError::forbidden("wrong_code"));
        }
        let knock = Knock {
            id: Uuid::new_v4().to_string(),
            number: random_number(),
            secret: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random::<32>()),
        };
        attempt.request = Some(Request {
            id: knock.id.clone(),
            secret_sha256: sha256(&knock.secret),
            sign_in: sign_in.to_string(),
            label: label.to_string(),
            machine,
            number: knock.number,
            answer: None,
        });
        Ok(knock)
    }

    /// The chat that `code` opens. Asking does not use the code up.
    pub(super) fn opens(&mut self, code: &str, now: Instant) -> Option<Uuid> {
        self.current(now)
            .filter(|attempt| attempt.has_code(code))?
            .open
    }

    /// When the code ends that a device can still use, or that has a device
    /// waiting.
    pub(super) fn ends_at(&mut self, now: Instant) -> Option<DateTime<Utc>> {
        let attempt = self.current(now)?;
        let answered = attempt.request.as_ref().and_then(|request| request.answer);
        answered.is_none().then_some(attempt.ends_at)
    }

    /// The device that waits for the owner's answer.
    pub(super) fn waiting(&mut self, now: Instant) -> Option<&Request> {
        let request = self.current(now)?.request.as_ref()?;
        request.answer.is_none().then_some(request)
    }

    /// The request that `secret` was made for, and the chat its code opens.
    pub(super) fn request_of(
        &mut self,
        secret: &str,
        now: Instant,
    ) -> Option<(&Request, Option<Uuid>)> {
        let attempt = self.current(now)?;
        let request = attempt.request.as_ref()?;
        let same = constant_time_eq(sha256(secret).as_bytes(), request.secret_sha256.as_bytes());
        same.then_some((request, attempt.open))
    }

    pub(super) fn refuse(&mut self, id: &str, now: Instant) -> Result<(), ApiError> {
        self.unanswered(id, now)?.answer = Some(Answer::Refused);
        Ok(())
    }

    /// Let the device in if `number` is the one it shows; a wrong number ends
    /// the request. When `save` fails the request keeps waiting.
    pub(super) fn accept<T>(
        &mut self,
        id: &str,
        number: u8,
        now: Instant,
        save: impl FnOnce(&Request) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let request = self.unanswered(id, now)?;
        if request.number != number {
            request.answer = Some(Answer::Refused);
            return Err(ApiError::forbidden("wrong_number")
                .saying("That was not the number, so the request is closed."));
        }
        let saved = save(request)?;
        request.answer = Some(Answer::Connected);
        Ok(saved)
    }

    pub(super) fn unanswered(&mut self, id: &str, now: Instant) -> Result<&mut Request, ApiError> {
        let attempt = self.current(now);
        let request = attempt.and_then(|attempt| attempt.request.as_mut());
        match request.filter(|request| request.id == id) {
            Some(request) if request.answer.is_none() => Ok(request),
            Some(_) => Err(ApiError::conflict("already_answered")
                .saying("This device has already got its answer.")),
            None => Err(ApiError::not_found("request_ended").saying("The device no longer waits.")),
        }
    }

    fn current(&mut self, now: Instant) -> Option<&mut Attempt> {
        self.attempt.take_if(|attempt| attempt.ends <= now);
        self.attempt.as_mut()
    }
}

/// From 10 to 99, each as likely as the others.
fn random_number() -> u8 {
    loop {
        let [byte] = random();
        // 180 is the largest multiple of 90 in a byte.
        if byte < 180 {
            return 10 + byte % 90;
        }
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system gives random bytes");
    bytes
}
