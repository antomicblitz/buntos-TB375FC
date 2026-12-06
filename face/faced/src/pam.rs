// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 로그인 암호 확인 (PAM 서비스 buntos-face: image/mkosi.extra/etc/pam.d/buntos-face). 얼굴을 등록하거나 지우기
//! 전에 서비스가 직접 암호를 확인한다. polkit을 거치지 않으므로 얼굴로 새 얼굴을 등록할 수 없다(ADR-016).
//!
//! 대화 함수는 잠금 화면의 것(greeter/src/lock/pam.rs)과 같다: 암호를 묻는 물음에만 답한다. 서비스는 root로 돌므로
//! pam_unix가 shadow를 바로 읽는다. 막히는 호출이라 따로 도는 스레드에서 부른다.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr,
};

const SERVICE: &str = "buntos-face";

// Linux-PAM의 값 (security/_pam_types.h)
const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_AUTH_ERR: c_int = 7;
const PAM_CRED_INSUFFICIENT: c_int = 8;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_MAXTRIES: c_int = 11;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 0x0001;
const MAX_MESSAGES: c_int = 32;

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

type Conversation = unsafe extern "C" fn(
    c_int,
    *mut *const PamMessage,
    *mut *mut PamResponse,
    *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<Conversation>,
    appdata_ptr: *mut c_void,
}

#[repr(C)]
struct PamHandle {
    _private: [u8; 0],
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(
        service: *const c_char,
        user: *const c_char,
        conversation: *const PamConv,
        handle: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(handle: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(handle: *mut PamHandle, status: c_int) -> c_int;
    fn pam_strerror(handle: *mut PamHandle, error: c_int) -> *const c_char;
}

/// 받은 암호. 다 쓰면 지운다
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // 안전: 살아 있는 Vec의 원소를 쓴다. 컴파일러가 지우기를 빼지 못하게 volatile로 쓴다
            unsafe { ptr::write_volatile(byte, 0) };
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Rejected,
    Failed(String),
}

/// uid의 계정 이름
pub fn user_name(uid: u32) -> Option<String> {
    let mut buffer = vec![0u8; 4096];
    // 안전: passwd와 버퍼는 이 함수 안에서 산다
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || passwd.pw_name.is_null() {
        return None;
    }
    // 안전: getpwuid_r이 버퍼 안에 NUL로 끝나는 이름을 넣었다
    Some(
        unsafe { CStr::from_ptr(passwd.pw_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// 계정 이름의 uid (StartVerifyFor, NotePasswordFor: PAM 모듈은 사용자를 이름으로 안다)
pub fn user_id(name: &str) -> Option<u32> {
    let name = CString::new(name).ok()?;
    let mut buffer = vec![0u8; 4096];
    // 안전: passwd와 버퍼는 이 함수 안에서 산다
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = ptr::null_mut();
    let status = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut passwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    Some(passwd.pw_uid)
}

/// `user`의 암호가 `password`인지 확인한다. 막히는 호출이다
pub fn authenticate(user: &str, password: &Secret) -> Outcome {
    if password.0.is_empty() || password.0.contains(&0) {
        return Outcome::Rejected;
    }
    let (Ok(service), Ok(user)) = (CString::new(SERVICE), CString::new(user)) else {
        return Outcome::Failed("the user name is not valid".into());
    };
    let conversation = PamConv {
        conv: Some(converse),
        appdata_ptr: ptr::from_ref(password).cast_mut().cast(),
    };
    let mut handle = ptr::null_mut();
    // 안전: 문자열은 NUL로 끝나고 pam_end까지 산다. conversation과 그 안의 password도 이 함수 안에서 산다
    let started = unsafe { pam_start(service.as_ptr(), user.as_ptr(), &conversation, &mut handle) };
    if started != PAM_SUCCESS || handle.is_null() {
        return Outcome::Failed(format!("pam_start failed ({started})"));
    }
    // 안전: pam_start가 준 핸들이다
    let mut status = unsafe { pam_authenticate(handle, PAM_DISALLOW_NULL_AUTHTOK) };
    if status == PAM_SUCCESS {
        // 막힌 계정, 지난 계정은 받지 않는다
        // 안전: 같은 핸들
        status = unsafe { pam_acct_mgmt(handle, 0) };
    }
    let outcome = match status {
        PAM_SUCCESS => Outcome::Accepted,
        PAM_AUTH_ERR | PAM_CRED_INSUFFICIENT | PAM_USER_UNKNOWN | PAM_MAXTRIES => Outcome::Rejected,
        status => Outcome::Failed(error_text(handle, status)),
    };
    // 안전: 같은 핸들을 한 번만 닫는다
    unsafe { pam_end(handle, status) };
    outcome
}

fn error_text(handle: *mut PamHandle, status: c_int) -> String {
    // 안전: pam_strerror는 정적 문자열이나 핸들에 딸린 문자열을 준다. 핸들을 닫기 전에 복사한다
    let text = unsafe { pam_strerror(handle, status) };
    if text.is_null() {
        return format!("PAM error {status}");
    }
    // 안전: NUL로 끝나는 C 문자열이다
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// PAM의 대화 함수 (greeter/src/lock/pam.rs와 같다)
unsafe extern "C" fn converse(
    count: c_int,
    messages: *mut *const PamMessage,
    responses: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int {
    if !(1..=MAX_MESSAGES).contains(&count)
        || messages.is_null()
        || responses.is_null()
        || data.is_null()
    {
        return PAM_CONV_ERR;
    }
    let count = count as usize;
    // 안전: authenticate가 appdata_ptr에 넣은 Secret이고, pam_authenticate가 도는 동안 산다
    let password = unsafe { &*data.cast::<Secret>() };
    // 안전: 답은 PAM이 free()로 지우므로 C 할당자로 0으로 채워 만든다
    let replies = unsafe { libc::calloc(count, size_of::<PamResponse>()) }.cast::<PamResponse>();
    if replies.is_null() {
        return PAM_BUF_ERR;
    }
    for index in 0..count {
        // 안전: Linux-PAM은 물음 포인터 count개의 배열을 넘긴다
        let message = unsafe { *messages.add(index) };
        let style = if message.is_null() {
            None
        } else {
            // 안전: PAM이 준 물음이다
            Some(unsafe { (*message).msg_style })
        };
        let answer = match style {
            Some(PAM_PROMPT_ECHO_OFF) => {
                let copy = c_copy(&password.0);
                if copy.is_null() {
                    // 안전: 지금까지 만든 답을 지운다
                    unsafe { free_replies(replies, count) };
                    return PAM_BUF_ERR;
                }
                copy
            }
            Some(PAM_ERROR_MSG | PAM_TEXT_INFO) => ptr::null_mut(),
            _ => {
                // 안전: 지금까지 만든 답을 지운다
                unsafe { free_replies(replies, count) };
                return PAM_CONV_ERR;
            }
        };
        // 안전: replies는 count개를 할당했다
        unsafe { (*replies.add(index)).resp = answer };
    }
    // 안전: PAM이 준 자리에 답 배열을 넘긴다. PAM이 지운다
    unsafe { *responses = replies };
    PAM_SUCCESS
}

fn c_copy(bytes: &[u8]) -> *mut c_char {
    // 안전: 길이+1 바이트를 할당해 내용과 NUL을 쓴다
    unsafe {
        let copy = libc::malloc(bytes.len() + 1).cast::<u8>();
        if copy.is_null() {
            return ptr::null_mut();
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), copy, bytes.len());
        *copy.add(bytes.len()) = 0;
        copy.cast()
    }
}

/// # Safety
/// `replies`는 calloc으로 `count`개를 할당한 배열이어야 한다
unsafe fn free_replies(replies: *mut PamResponse, count: usize) {
    for index in 0..count {
        // 안전: 부르는 쪽이 보장한다
        let answer = unsafe { (*replies.add(index)).resp };
        if !answer.is_null() {
            // 안전: c_copy가 만든 NUL로 끝나는 문자열이다
            unsafe {
                let length = libc::strlen(answer);
                ptr::write_bytes(answer, 0, length);
                libc::free(answer.cast());
            }
        }
    }
    // 안전: calloc한 배열이다
    unsafe { libc::free(replies.cast()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_passwords_are_rejected_without_asking_pam() {
        assert_eq!(authenticate("nobody", &Secret::new("")), Outcome::Rejected);
        assert_eq!(
            authenticate("nobody", &Secret::new("a\0b")),
            Outcome::Rejected
        );
    }

    #[test]
    fn root_has_a_name() {
        assert_eq!(user_name(0).as_deref(), Some("root"));
    }
}
