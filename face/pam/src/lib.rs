// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! PAM 모듈 `pam_buntos_face.so` (ADR-016 3단계). sudo와 관리자 인증(polkit)의 PAM 서비스에서 암호 앞에 두어, 얼굴
//! 확인 서비스(face/faced, `org.buntos.Face1`)에 그 사용자의 얼굴을 한 번 확인하게 한다. `pam_fprintd`와 같은 꼴이다:
//! 카메라, 등록한 얼굴, 규칙(부팅 뒤, 48시간, 다섯 번 실패)은 서비스가 지키고, 이 모듈은 묻고 기다리기만 한다.
//!
//! 인자:
//! - `purpose=sudo` / `purpose=admin`: 얼굴을 확인한다. 맞으면 PAM_SUCCESS, 그 밖(맞지 않음, 어두움, 서비스가 없음,
//!   등록하지 않음, 꺼 둠, 원격 로그인, 시간 넘김)은 PAM_AUTH_ERR이나 PAM_AUTHINFO_UNAVAIL이다. PAM 설정은
//!   `[success=done default=ignore]`로 두어 실패하면 다음 줄의 암호로 넘어간다(image/mkosi.extra/etc/pam.d/sudo)
//! - `note-password`: 암호 줄 뒤에 둔다. 암호로 통과했다고 서비스에 알려 48시간 시계를 되돌리고 PAM_IGNORE를 낸다
//!
//! 잠김을 막으려고 이 모듈은 어떤 경우에도 암호 길을 막지 않는다: 패닉은 잡아 PAM_AUTHINFO_UNAVAIL로 바꾸고, 서비스가
//! 답하지 않으면 시간을 넘겨 넘어간다. `/etc/buntos/face-pam.off`가 있으면 아무것도 하지 않는다(기기에서 급히 끌 때).

use std::{
    env,
    ffi::{CStr, CString, c_char, c_int, c_void},
    panic,
    path::Path,
    ptr,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use zbus::{
    blocking::{Connection, Proxy, connection},
    names::{BusName, OwnedUniqueName},
};

// Linux-PAM의 값 (security/_pam_types.h)
const PAM_SUCCESS: c_int = 0;
const PAM_AUTH_ERR: c_int = 7;
const PAM_AUTHINFO_UNAVAIL: c_int = 9;
const PAM_IGNORE: c_int = 25;
const PAM_RHOST: c_int = 4;
const PAM_CONV: c_int = 5;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConvFn = unsafe extern "C" fn(
    c_int,
    *mut *const PamMessage,
    *mut *mut PamResponse,
    *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<ConvFn>,
    appdata_ptr: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_get_user(pamh: *mut c_void, user: *mut *const c_char, prompt: *const c_char) -> c_int;
    fn pam_get_item(pamh: *const c_void, item_type: c_int, item: *mut *const c_void) -> c_int;
}

const SERVICE: &str = "org.buntos.Face1";
const PATH: &str = "/org/buntos/Face1";
/// 시스템 버스의 소켓. 환경 변수(DBUS_SYSTEM_BUS_ADDRESS)는 보지 않는다: sudo는 부른 사용자의 환경으로 돌고, 그
/// 사용자가 가짜 버스를 가리켜 가짜 "맞음"을 받게 할 수 있다
const SYSTEM_BUS: &str = "unix:path=/run/dbus/system_bus_socket";
/// 꺼 두는 표시 파일 (root만 만든다)
const OFF_SWITCH: &str = "/etc/buntos/face-pam.off";
/// 서비스의 확인은 카메라를 켜는 시간을 넣어 5초다(face/faced/README.md). 서비스가 떠야 하는 시간(D-Bus 활성화)과
/// 여유를 더해 이만큼 기다린 뒤 그만두고 암호로 넘어간다
const LIMIT: Duration = Duration::from_secs(12);

/// 모듈이 할 일 (PAM 설정의 인자)
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Verify(&'static str),
    NotePassword,
}

fn parse_args(args: &[String]) -> Option<Mode> {
    let mut mode = None;
    for arg in args {
        mode = match arg.as_str() {
            "purpose=sudo" => Some(Mode::Verify("sudo")),
            "purpose=admin" => Some(Mode::Verify("admin")),
            "note-password" => Some(Mode::NotePassword),
            _ => return None,
        };
    }
    mode
}

/// 원격에서 온 인증이다. 그때 카메라 앞의 사람은 인증하는 사람이 아니다
fn is_remote(rhost: Option<&str>, var: impl Fn(&str) -> Option<String>) -> bool {
    if rhost.is_some_and(|host| !host.is_empty() && host != "localhost") {
        return true;
    }
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|name| var(name).is_some_and(|value| !value.is_empty()))
}

/// 사람에게 보일 글. 로캘이 한국어면 한국어, 아니면 영어다
struct Text {
    korean: bool,
}

impl Text {
    fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| var(name).filter(|value| !value.is_empty()))
            .unwrap_or_default();
        Self {
            korean: locale.starts_with("ko"),
        }
    }

    fn pick(&self, korean: &'static str, english: &'static str) -> &'static str {
        if self.korean { korean } else { english }
    }

    /// 확인 상태(VerifyStatus의 state, detail)에 맞는 글과 그 종류
    fn status(&self, state: &str, detail: &str) -> Option<(c_int, &'static str)> {
        Some(match (state, detail) {
            ("scanning", _) => (
                PAM_TEXT_INFO,
                self.pick("얼굴을 확인하는 중입니다…", "Looking for your face…"),
            ),
            ("match", _) => (
                PAM_TEXT_INFO,
                self.pick("얼굴로 확인했습니다.", "Recognized your face."),
            ),
            ("no-match", _) => (
                PAM_ERROR_MSG,
                self.pick(
                    "얼굴이 맞지 않습니다. 암호를 입력하세요.",
                    "Your face was not recognized. Enter your password.",
                ),
            ),
            ("dark", _) => (
                PAM_ERROR_MSG,
                self.pick(
                    "너무 어둡습니다. 암호를 입력하세요.",
                    "It is too dark. Enter your password.",
                ),
            ),
            ("password-required", "boot") => (
                PAM_TEXT_INFO,
                self.pick(
                    "다시 시작한 뒤에는 암호가 필요합니다.",
                    "Your password is required after a restart.",
                ),
            ),
            ("password-required", "timeout") => (
                PAM_TEXT_INFO,
                self.pick(
                    "한동안 암호를 쓰지 않아 암호가 필요합니다.",
                    "Your password is required because it has not been used for a while.",
                ),
            ),
            ("password-required", _) => (
                PAM_TEXT_INFO,
                self.pick(
                    "얼굴 확인에 여러 번 실패해 암호가 필요합니다.",
                    "Your password is required after several failed attempts.",
                ),
            ),
            _ => return None,
        })
    }
}

/// 확인이 끝난 상태를 PAM의 답으로 바꾼다. 끝나지 않은 상태(scanning)는 None
fn outcome(state: &str) -> Option<c_int> {
    match state {
        "match" => Some(PAM_SUCCESS),
        "no-match" | "dark" => Some(PAM_AUTH_ERR),
        "cancelled" | "password-required" => Some(PAM_AUTHINFO_UNAVAIL),
        _ => None,
    }
}

/// PAM 대화로 글 한 줄을 보인다 (sudo는 터미널에, polkit은 관리자 인증 창에)
fn say(pamh: *mut c_void, style: c_int, text: &str) {
    let Ok(text) = CString::new(text) else {
        return;
    };
    let mut item: *const c_void = ptr::null();
    // 안전: PAM이 준 손잡이에서 대화 함수를 읽는다
    if unsafe { pam_get_item(pamh, PAM_CONV, &mut item) } != PAM_SUCCESS || item.is_null() {
        return;
    }
    let conv = unsafe { &*item.cast::<PamConv>() };
    let Some(function) = conv.conv else {
        return;
    };
    let message = PamMessage {
        msg_style: style,
        msg: text.as_ptr(),
    };
    let mut messages = [&raw const message];
    let mut replies: *mut PamResponse = ptr::null_mut();
    // 안전: 메시지는 이 호출 동안 산다. 답은 PAM 규약대로 malloc한 것이고 여기서 놓는다
    unsafe {
        function(1, messages.as_mut_ptr(), &mut replies, conv.appdata_ptr);
        if !replies.is_null() {
            if !(*replies).resp.is_null() {
                libc::free((*replies).resp.cast());
            }
            libc::free(replies.cast());
        }
    }
}

/// 시스템 기록(authpriv)에 한 줄을 남긴다. 사람에게는 보이지 않고, 얼굴로 넘어가지 못한 까닭을 기기에서 볼 때 쓴다
fn log(line: &str) {
    let Ok(line) = CString::new(format!("pam_buntos_face: {line}")) else {
        return;
    };
    // 안전: 형식 글과 인자는 NUL로 끝난다
    unsafe {
        libc::syslog(
            libc::LOG_AUTHPRIV | libc::LOG_NOTICE,
            c"%s".as_ptr(),
            line.as_ptr(),
        )
    };
}

fn system_bus() -> zbus::Result<Connection> {
    connection::Builder::address(SYSTEM_BUS)?.build()
}

fn face_proxy(bus: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(bus, SERVICE, PATH, SERVICE)
}

/// 서비스에 `user`의 얼굴을 확인하게 하고 끝날 때까지 기다린다
fn verify(pamh: *mut c_void, user: &str, purpose: &str, text: &Text) -> c_int {
    let bus = match system_bus() {
        Ok(bus) => bus,
        Err(err) => {
            log(&format!("cannot reach the system bus: {err}"));
            return PAM_AUTHINFO_UNAVAIL;
        }
    };
    let proxy = match face_proxy(&bus) {
        Ok(proxy) => proxy,
        Err(err) => {
            log(&format!("cannot reach {SERVICE}: {err}"));
            return PAM_AUTHINFO_UNAVAIL;
        }
    };
    // 신호는 답보다 먼저 올 수 있으므로 부르기 전에 받기 시작한다. 받는 일은 따로 도는 스레드가 하고, 여기서는 시간을
    // 재며 기다린다(막히는 반복자에는 시간 제한이 없다)
    let signals = match proxy.receive_signal("VerifyStatus") {
        Ok(signals) => signals,
        Err(err) => {
            log(&format!("cannot watch VerifyStatus: {err}"));
            return PAM_AUTHINFO_UNAVAIL;
        }
    };
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for message in signals {
            let header = message.header();
            let from = header.sender().map(|name| name.to_string());
            if let Ok((session, state, detail, _)) = message
                .body()
                .deserialize::<(String, String, String, f64)>()
                && sender.send((from, session, state, detail)).is_err()
            {
                break;
            }
        }
    });
    // 등록하지 않았거나, 쓰는 곳에서 껐거나, 카메라가 없거나 바쁘면 서비스가 오류로 답한다. 조용히 암호로 넘어간다
    let session = match proxy.call::<_, _, String>("StartVerifyFor", &(user, purpose)) {
        Ok(session) => session,
        Err(err) => {
            log(&format!("no face check for {user} ({purpose}): {err}"));
            return PAM_AUTHINFO_UNAVAIL;
        }
    };
    // 서비스의 진짜 이름. 시스템 버스에서는 다른 프로그램도 신호를 보낼 수 있으므로 이 이름이 보낸 것만 믿는다
    let owner: Option<OwnedUniqueName> = zbus::blocking::fdo::DBusProxy::new(&bus)
        .ok()
        .and_then(|dbus| dbus.get_name_owner(BusName::try_from(SERVICE).ok()?).ok());
    let Some(owner) = owner else {
        log("cannot find the owner of the face service");
        return PAM_AUTHINFO_UNAVAIL;
    };
    let begun = Instant::now();
    let mut told_scanning = false;
    while let Some(left) = LIMIT.checked_sub(begun.elapsed()) {
        let Ok((from, got, state, detail)) = receiver.recv_timeout(left) else {
            break;
        };
        if got != session || from.as_deref() != Some(owner.as_str()) {
            continue;
        }
        if state == "scanning" && std::mem::replace(&mut told_scanning, true) {
            continue;
        }
        if let Some((style, line)) = text.status(&state, &detail) {
            say(pamh, style, line);
        }
        if let Some(result) = outcome(&state) {
            return result;
        }
    }
    // 서비스가 답하지 않았다. 카메라를 끄게 하고 암호로 넘어간다
    log(&format!(
        "the face check for {user} ({purpose}) did not finish in time"
    ));
    let _ = proxy.call::<_, _, ()>("CancelVerify", &(session.as_str(),));
    PAM_AUTHINFO_UNAVAIL
}

/// 암호로 통과했다고 서비스에 알린다 (48시간 시계)
fn note_password(user: &str) {
    if let Ok(bus) = system_bus()
        && let Ok(proxy) = face_proxy(&bus)
    {
        let _ = proxy.call::<_, _, ()>("NotePasswordFor", &(user,));
    }
}

fn user_of(pamh: *mut c_void) -> Option<String> {
    let mut user: *const c_char = ptr::null();
    // 안전: PAM이 준 손잡이. 이름은 PAM이 쥔 글이라 베낀다
    if unsafe { pam_get_user(pamh, &mut user, ptr::null()) } != PAM_SUCCESS || user.is_null() {
        return None;
    }
    let user = unsafe { CStr::from_ptr(user) }.to_str().ok()?.to_owned();
    (!user.is_empty()).then_some(user)
}

fn rhost_of(pamh: *mut c_void) -> Option<String> {
    let mut item: *const c_void = ptr::null();
    // 안전: PAM_RHOST는 NUL로 끝나는 글이다
    if unsafe { pam_get_item(pamh, PAM_RHOST, &mut item) } != PAM_SUCCESS || item.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(item.cast()) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn authenticate(pamh: *mut c_void, args: &[String]) -> c_int {
    let Some(mode) = parse_args(args) else {
        log(&format!("unknown arguments {args:?}"));
        return PAM_AUTHINFO_UNAVAIL;
    };
    if Path::new(OFF_SWITCH).exists() {
        return PAM_IGNORE;
    }
    let Some(user) = user_of(pamh) else {
        log("PAM has no user name");
        return PAM_AUTHINFO_UNAVAIL;
    };
    match mode {
        Mode::NotePassword => {
            note_password(&user);
            PAM_IGNORE
        }
        Mode::Verify(purpose) => {
            let var = |name: &str| env::var(name).ok();
            if is_remote(rhost_of(pamh).as_deref(), var) {
                log(&format!("{user} signs in remotely; not using the camera"));
                return PAM_AUTHINFO_UNAVAIL;
            }
            verify(pamh, &user, purpose, &Text::from_env(var))
        }
    }
}

/// PAM 설정의 인자 (argc, argv)
fn args_of(argc: c_int, argv: *const *const c_char) -> Vec<String> {
    if argv.is_null() {
        return Vec::new();
    }
    (0..usize::try_from(argc).unwrap_or(0))
        .filter_map(|index| {
            // 안전: PAM이 argc개의 NUL로 끝나는 글을 준다
            let arg = unsafe { *argv.add(index) };
            (!arg.is_null()).then(|| {
                unsafe { CStr::from_ptr(arg) }
                    .to_string_lossy()
                    .into_owned()
            })
        })
        .collect()
}

/// # Safety
/// PAM이 부른다
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_authenticate(
    pamh: *mut c_void,
    _flags: c_int,
    argc: c_int,
    argv: *const *const c_char,
) -> c_int {
    let args = args_of(argc, argv);
    // 패닉이 C로 넘어가면 PAM을 부른 프로그램(sudo)이 죽어 암호 길까지 막힌다. 잡아서 넘어간다
    let pamh = pamh as usize;
    panic::catch_unwind(move || authenticate(pamh as *mut c_void, &args))
        .unwrap_or(PAM_AUTHINFO_UNAVAIL)
}

/// 자격 증명은 다루지 않는다
///
/// # Safety
/// PAM이 부른다
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_setcred(
    _pamh: *mut c_void,
    _flags: c_int,
    _argc: c_int,
    _argv: *const *const c_char,
) -> c_int {
    PAM_IGNORE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn arguments_choose_what_the_module_does() {
        assert_eq!(
            parse_args(&args(&["purpose=sudo"])),
            Some(Mode::Verify("sudo"))
        );
        assert_eq!(
            parse_args(&args(&["purpose=admin"])),
            Some(Mode::Verify("admin"))
        );
        assert_eq!(
            parse_args(&args(&["note-password"])),
            Some(Mode::NotePassword)
        );
        // 모르는 인자나 인자 없음은 아무것도 하지 않는다(잘못 쓴 설정이 얼굴을 묻지 않게)
        assert_eq!(parse_args(&args(&["purpose=unlock"])), None);
        assert_eq!(parse_args(&args(&[])), None);
    }

    #[test]
    fn remote_logins_never_use_the_camera() {
        let none = |_: &str| None;
        assert!(!is_remote(None, none));
        assert!(!is_remote(Some(""), none));
        assert!(!is_remote(Some("localhost"), none));
        assert!(is_remote(Some("10.0.0.2"), none));
        let ssh =
            |name: &str| (name == "SSH_CONNECTION").then(|| "10.0.0.2 5 10.0.0.1 22".to_owned());
        assert!(is_remote(None, ssh));
    }

    #[test]
    fn only_a_match_passes() {
        assert_eq!(outcome("match"), Some(PAM_SUCCESS));
        assert_eq!(outcome("no-match"), Some(PAM_AUTH_ERR));
        assert_eq!(outcome("dark"), Some(PAM_AUTH_ERR));
        assert_eq!(outcome("cancelled"), Some(PAM_AUTHINFO_UNAVAIL));
        assert_eq!(outcome("password-required"), Some(PAM_AUTHINFO_UNAVAIL));
        assert_eq!(outcome("scanning"), None);
    }

    #[test]
    fn messages_follow_the_locale() {
        let korean =
            Text::from_env(|name: &str| (name == "LANG").then(|| "ko_KR.UTF-8".to_owned()));
        let english = Text::from_env(|_: &str| None);
        assert_eq!(
            korean.status("match", "").unwrap().1,
            "얼굴로 확인했습니다."
        );
        assert_eq!(
            english.status("match", "").unwrap().1,
            "Recognized your face."
        );
        assert_eq!(korean.status("cancelled", ""), None);
    }
}
