// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `org.buntos.Face1` (README.md). 모든 메서드는 부른 프로세스의 사용자(D-Bus가 알려 주는 uid)에 대해 동작하고,
//! 신호는 부른 프로세스에만 보낸다. 카메라는 한 번에 한 일만 쓴다.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_io::Timer;
use zbus::{
    Connection, fdo, interface,
    message::Header,
    names::{BusName, OwnedUniqueName},
};

use crate::{
    Backend, INTERFACE, OBJECT_PATH,
    camera::{self, Probe},
    fake, live,
    pam::{self, Outcome, Secret},
    rules::Rules,
    store::Store,
};

/// 카메라를 못 찾았을 때 다시 묻기까지 (부팅 중 카메라 드라이버가 늦게 오르거나, USB 카메라를 꽂았다)
const PROBE_AGAIN: Duration = Duration::from_secs(10);

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.buntos.Face1.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// 얼굴 인식을 쓸 수 없다 (카메라나 엔진이 없다)
    Unavailable(String),
    WrongPassword(String),
    NotEnrolled(String),
    AlreadyEnrolled(String),
    TooManyAppearances(String),
    NoSuchAppearance(String),
    /// 카메라를 다른 일이 쓰고 있다
    Busy(String),
    NoSuchSession(String),
    InvalidArgs(String),
    /// root만 부를 수 있는 메서드다 (StartVerifyFor, NotePasswordFor)
    AccessDenied(String),
    Failed(String),
}

impl From<fdo::Error> for Error {
    fn from(err: fdo::Error) -> Self {
        Self::ZBus(err.into())
    }
}

pub struct Face {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    backend: Backend,
    /// 카메라 백엔드: 엔진에게 카메라 목록을 물은 결과
    probe: Mutex<Probed>,
    pub(crate) store: Store,
    state: Mutex<State>,
}

/// 카메라 목록을 물은 결과와 그때
#[derive(Default)]
struct Probed {
    at: Option<Instant>,
    result: Option<Probe>,
}

impl Probed {
    /// 다시 물을 때가 아니다. 카메라를 찾았으면 계속 쓴다(일이 카메라를 찾지 못하면 그때 버린다). 못 찾았으면
    /// PROBE_AGAIN 뒤에 다시 묻는다
    fn fresh(&self) -> bool {
        match (&self.result, self.at) {
            (Some(Probe::Found(_)), _) => true,
            (Some(_), Some(at)) => at.elapsed() < PROBE_AGAIN,
            _ => false,
        }
    }
}

#[derive(Default)]
struct State {
    /// 카메라를 쥔 일
    camera: Option<Camera>,
    sessions: HashMap<String, Session>,
    rules: HashMap<u32, Rules>,
    /// 다른 프로그램의 확인을 받아 보는 셸 (WatchRequests)
    watchers: Vec<(OwnedUniqueName, u32)>,
    next: u64,
    /// 시스템이 잠들려 한다 (logind의 PrepareForSleep). 깰 때까지 카메라를 켜지 않는다. None은 아직 모른다(막 떴다)
    sleeping: Option<bool>,
}

struct Camera {
    session: String,
    purpose: String,
}

struct Session {
    owner: OwnedUniqueName,
    cancel: Arc<AtomicBool>,
    resume: Option<async_channel::Sender<()>>,
    /// 부른 프로세스가 버스를 떠나도 이어 간다 (SimulateRequest: 다른 프로그램의 확인을 흉내 내므로 부른 시험 도구가
    /// 곧 끝나도 된다)
    detached: bool,
}

/// 부른 프로세스의 uid와 버스 이름
async fn caller(
    header: &Header<'_>,
    connection: &Connection,
) -> Result<(u32, OwnedUniqueName), Error> {
    let sender = header
        .sender()
        .ok_or_else(|| Error::Failed("the message has no sender".into()))?;
    let uid = fdo::DBusProxy::new(connection)
        .await?
        .get_connection_unix_user(BusName::Unique(sender.clone()))
        .await?;
    Ok((uid, OwnedUniqueName::from(sender.to_owned())))
}

/// 카메라 속성이 바뀌었다고 알린다 (셸의 메뉴 막대 표시)
async fn notify_camera(connection: Connection) {
    let Ok(interface) = connection
        .object_server()
        .interface::<_, Face>(OBJECT_PATH)
        .await
    else {
        return;
    };
    let emitter = interface.signal_emitter();
    let face = interface.get().await;
    let _ = face.camera_in_use_changed(emitter).await;
    let _ = face.camera_purpose_changed(emitter).await;
}

/// 한 일의 신호를 그 일을 부른 프로세스에 보낸다
pub(crate) struct Reporter {
    connection: Connection,
    owner: OwnedUniqueName,
    session: String,
    /// sudo·관리자 인증의 확인(StartVerifyFor)이면 확인의 쓰임과 그 사용자의 셸(WatchRequests). 확인 상태를
    /// RequestStatus로도 보내 셸이 확인 판과 관리자 인증 창의 얼굴 표시를 움직인다
    requests: Option<(String, Vec<OwnedUniqueName>)>,
}

impl Reporter {
    pub(crate) async fn enroll(
        &self,
        step: &str,
        progress: f64,
        hint: &str,
        (yaw, pitch): (f64, f64),
    ) {
        let body = (self.session.as_str(), step, progress, hint, yaw, pitch);
        let _ = self
            .connection
            .emit_signal(
                Some(self.owner.as_str()),
                OBJECT_PATH,
                INTERFACE,
                "EnrollStatus",
                &body,
            )
            .await;
    }

    /// 등록 원의 미리 보기 (RGB, 한 줄에 width × 3바이트). 등록을 시작한 프로세스에만 간다
    pub(crate) async fn preview(&self, width: u32, height: u32, rgb: &[u8]) {
        let body = (self.session.as_str(), width, height, rgb);
        let _ = self
            .connection
            .emit_signal(
                Some(self.owner.as_str()),
                OBJECT_PATH,
                INTERFACE,
                "EnrollPreview",
                &body,
            )
            .await;
    }

    pub(crate) async fn verify(&self, state: &str, detail: &str, seconds: f64) {
        let body = (self.session.as_str(), state, detail, seconds);
        let _ = self
            .connection
            .emit_signal(
                Some(self.owner.as_str()),
                OBJECT_PATH,
                INTERFACE,
                "VerifyStatus",
                &body,
            )
            .await;
        if let Some((purpose, watchers)) = &self.requests {
            for watcher in watchers {
                let _ = self
                    .connection
                    .emit_signal(
                        Some(watcher.as_str()),
                        OBJECT_PATH,
                        INTERFACE,
                        "RequestStatus",
                        &(self.session.as_str(), purpose.as_str(), state),
                    )
                    .await;
            }
        }
    }
}

impl Inner {
    fn available(&self) -> Result<(), Error> {
        match &self.backend {
            Backend::Fake => Ok(()),
            Backend::None(reason) => Err(Error::Unavailable((*reason).into())),
            Backend::Camera(_) => match &self.probe.lock().unwrap().result {
                Some(Probe::Found(_)) => Ok(()),
                Some(Probe::Failed(_)) => Err(Error::Unavailable("engine-error".into())),
                _ => Err(Error::Unavailable("no-camera".into())),
            },
        }
    }

    /// Backend 속성: 카메라 백엔드는 카메라를 찾았을 때만 camera다
    fn backend_name(&self) -> &'static str {
        match &self.backend {
            Backend::Fake => "fake",
            Backend::Camera(_) if self.available().is_ok() => "camera",
            _ => "none",
        }
    }

    /// Reason 속성: 쓸 수 없을 때의 까닭 (no-camera, no-engine, engine-error)
    fn reason(&self) -> String {
        match self.available() {
            Err(Error::Unavailable(reason)) => reason,
            _ => String::new(),
        }
    }

    /// 카메라 백엔드면 카메라가 있는지 엔진에게 묻는다. 아는 답이 오래됐을 때만 묻는다(Probed::fresh)
    async fn refresh(&self) {
        let Backend::Camera(setup) = &self.backend else {
            return;
        };
        if self.probe.lock().unwrap().fresh() {
            return;
        }
        let setup = setup.clone();
        let result = blocking::unblock(move || camera::probe(&setup)).await;
        let mut probe = self.probe.lock().unwrap();
        if probe.result.as_ref() != Some(&result) {
            eprintln!("buntos-faced: {result}");
        }
        probe.result = Some(result);
        probe.at = Some(Instant::now());
    }

    /// 카메라 백엔드가 쓸 카메라의 ID
    fn camera_id(&self) -> Option<String> {
        match &self.probe.lock().unwrap().result {
            Some(Probe::Found(camera)) => Some(camera.id.clone()),
            _ => None,
        }
    }

    /// 엔진이 카메라를 찾지 못했다(뽑았다): 다음에 다시 묻는다
    pub(crate) fn camera_lost(&self) {
        let mut probe = self.probe.lock().unwrap();
        probe.result = Some(Probe::NoCamera);
        probe.at = Some(Instant::now());
    }

    /// 잠들려 하는지 모르거나 잠들려 한다고 알고 있으면 logind에게 묻는다(PreparingForSleep). 이 서비스는 잠드는
    /// 도중에도 뜰 수 있고(잠금 화면이 불러 깨운다), 깬 뒤 같은 신호(PrepareForSleep(false))를 받은 잠금 화면의 요청이
    /// 이 서비스가 그 신호를 처리하기보다 먼저 닿을 수 있다. 묻는 동안 신호가 오면 신호를 따른다. 지금 잠들려 하는지
    /// 돌려준다
    async fn check_sleep(&self, connection: &Connection) -> bool {
        let before = self.state.lock().unwrap().sleeping;
        if before == Some(false) {
            return false;
        }
        let reply = connection
            .call_method(
                Some(crate::LOGIN1),
                crate::LOGIN1_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(crate::LOGIN1_MANAGER, "PreparingForSleep"),
            )
            .await;
        let preparing = reply.ok().and_then(|reply| {
            let value = reply
                .body()
                .deserialize::<zbus::zvariant::OwnedValue>()
                .ok()?;
            bool::try_from(value).ok()
        });
        let mut state = self.state.lock().unwrap();
        if let Some(preparing) = preparing
            && state.sleeping == before
        {
            state.sleeping = Some(preparing);
        }
        state.sleeping == Some(true)
    }

    /// 새 일을 만들고 카메라를 쥔다. 카메라를 다른 일이 쓰고 있으면 Busy
    fn begin(
        &self,
        prefix: &str,
        purpose: &str,
        owner: &OwnedUniqueName,
        resume: Option<async_channel::Sender<()>>,
    ) -> Result<(String, Arc<AtomicBool>), Error> {
        let mut state = self.state.lock().unwrap();
        if state.sleeping == Some(true) {
            return Err(Error::Busy("the system is going to sleep".into()));
        }
        if state.camera.is_some() {
            return Err(Error::Busy("the camera is in use".into()));
        }
        state.next += 1;
        let session = format!("{prefix}-{}", state.next);
        let cancel = Arc::new(AtomicBool::new(false));
        state.camera = Some(Camera {
            session: session.clone(),
            purpose: purpose.to_owned(),
        });
        state.sessions.insert(
            session.clone(),
            Session {
                owner: owner.clone(),
                cancel: cancel.clone(),
                resume,
                detached: false,
            },
        );
        Ok((session, cancel))
    }

    /// 일을 끝내고 카메라를 놓는다
    fn finish(&self, session: &str) {
        let mut state = self.state.lock().unwrap();
        if state
            .camera
            .as_ref()
            .is_some_and(|camera| camera.session == session)
        {
            state.camera = None;
        }
        state.sessions.remove(session);
    }

    pub(crate) fn rules<T>(&self, uid: u32, f: impl FnOnce(&mut Rules) -> T) -> T {
        f(self.state.lock().unwrap().rules.entry(uid).or_default())
    }

    /// 로그인 암호를 PAM으로 확인한다. 맞으면 규칙의 시계를 되돌린다
    async fn check_password(&self, uid: u32, password: &str) -> Result<(), Error> {
        let user = pam::user_name(uid)
            .ok_or_else(|| Error::Failed(format!("there is no account for uid {uid}")))?;
        let secret = Secret::new(password);
        match blocking::unblock(move || pam::authenticate(&user, &secret)).await {
            Outcome::Accepted => {
                self.rules(uid, Rules::password_used);
                Ok(())
            }
            Outcome::Rejected => Err(Error::WrongPassword("the password is not correct".into())),
            Outcome::Failed(why) => Err(Error::Failed(why)),
        }
    }
}

impl Face {
    pub fn new(backend: Backend, store: Store) -> Self {
        Self {
            inner: Arc::new(Inner {
                backend,
                probe: Mutex::default(),
                store,
                state: Mutex::default(),
            }),
        }
    }

    /// 그 일을 시작한 프로세스만 그 일을 이어 가거나 그만둔다
    fn owned_session(&self, session: &str, owner: &OwnedUniqueName) -> Result<(), Error> {
        let state = self.inner.state.lock().unwrap();
        match state.sessions.get(session) {
            Some(found) if &found.owner == owner => Ok(()),
            _ => Err(Error::NoSuchSession(session.to_owned())),
        }
    }

    fn cancel_session(&self, session: &str) {
        let state = self.inner.state.lock().unwrap();
        if let Some(found) = state.sessions.get(session) {
            found.cancel();
        }
    }

    /// 잠들기 직전(참)과 깬 뒤(거짓). 잠들기 직전에는 카메라를 쓰는 모든 일을 그만둔다: 카메라가 켜진 채면 카메라
    /// 드라이버가 잠자기를 거절하고, 켜는 도중이면 엔진이 얼지 못해 잠들기가 실패한다(2026-11-30 TB375FC). 깰 때까지
    /// 새 일을 받지 않는다
    pub fn prepare_for_sleep(&self, sleeping: bool) {
        let mut state = self.inner.state.lock().unwrap();
        state.sleeping = Some(sleeping);
        if sleeping {
            for session in state.sessions.values() {
                session.cancel();
            }
        }
    }

    /// 지금 잠들려 하는지 (logind에게 묻는다. Inner::check_sleep)
    pub async fn check_sleep(&self, connection: &Connection) -> bool {
        self.inner.check_sleep(connection).await
    }

    /// 카메라를 쥔 일이 없다
    pub fn camera_free(&self) -> bool {
        self.inner.state.lock().unwrap().camera.is_none()
    }

    /// 프로세스가 버스를 떠났다: 그 프로세스가 시작한 일을 그만두고(카메라를 끈다) 받아 보기를 지운다.
    /// 등록하던 시스템 설정이 죽어도 카메라가 제한 시간까지 켜져 있지 않게 한다
    pub fn client_left(&self, name: &str) {
        let mut state = self.inner.state.lock().unwrap();
        state
            .watchers
            .retain(|(watcher, _)| watcher.as_str() != name);
        for session in state.sessions.values() {
            if session.owner.as_str() == name && !session.detached {
                session.cancel();
            }
        }
    }
}

impl Session {
    fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(resume) = &self.resume {
            let _ = resume.try_send(());
        }
    }
}

#[interface(name = "org.buntos.Face1")]
impl Face {
    #[zbus(property)]
    async fn available(&self) -> bool {
        self.inner.refresh().await;
        self.inner.available().is_ok()
    }

    #[zbus(property)]
    async fn backend(&self) -> String {
        self.inner.refresh().await;
        self.inner.backend_name().to_owned()
    }

    #[zbus(property)]
    async fn reason(&self) -> String {
        self.inner.refresh().await;
        self.inner.reason()
    }

    #[zbus(property)]
    fn camera_in_use(&self) -> bool {
        self.inner.state.lock().unwrap().camera.is_some()
    }

    #[zbus(property)]
    fn camera_purpose(&self) -> String {
        self.inner
            .state
            .lock()
            .unwrap()
            .camera
            .as_ref()
            .map(|camera| camera.purpose.clone())
            .unwrap_or_default()
    }

    /// (등록했는가, 모습 목록(ID, 종류, 등록한 때), 쓰는 곳)
    async fn get_enrollment(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(bool, Vec<(String, String, i64)>, HashMap<String, bool>), Error> {
        let (uid, _) = caller(&header, connection).await?;
        let data = self.inner.store.load(uid);
        let appearances = data
            .appearances
            .iter()
            .map(|appearance| {
                (
                    appearance.id.clone(),
                    appearance.kind.clone(),
                    appearance.created,
                )
            })
            .collect();
        let usage = HashMap::from([
            ("unlock".to_owned(), data.usage.unlock),
            ("sudo".to_owned(), data.usage.sudo),
            ("admin".to_owned(), data.usage.admin),
        ]);
        Ok((data.enrolled(), appearances, usage))
    }

    async fn set_usage(
        &self,
        purpose: String,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (uid, _) = caller(&header, connection).await?;
        let mut data = self.inner.store.load(uid);
        if !data.usage.set(&purpose, enabled) {
            return Err(Error::InvalidArgs(format!("unknown purpose {purpose:?}")));
        }
        self.inner
            .store
            .save(uid, &data)
            .map_err(|err| Error::Failed(err.to_string()))
    }

    /// 로그인 암호를 확인한 뒤 등록을 시작한다. `alternate`면 추가 모습이다
    async fn start_enroll(
        &self,
        password: String,
        alternate: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        self.inner.refresh().await;
        self.inner.available()?;
        let (uid, owner) = caller(&header, connection).await?;
        let data = self.inner.store.load(uid);
        let Some(id) = data.next_id(alternate) else {
            return Err(if !alternate {
                Error::AlreadyEnrolled("the base appearance exists; add an alternate one".into())
            } else if !data.enrolled() {
                Error::NotEnrolled("enroll the base appearance first".into())
            } else {
                Error::TooManyAppearances("three alternate appearances at most".into())
            });
        };
        self.inner.check_password(uid, &password).await?;
        self.inner.check_sleep(connection).await;
        let (sender, receiver) = async_channel::bounded(1);
        let (session, cancel) = self.inner.begin("enroll", "enroll", &owner, Some(sender))?;
        let reporter = Reporter {
            connection: connection.clone(),
            owner,
            session: session.clone(),
            requests: None,
        };
        let inner = self.inner.clone();
        let task_connection = connection.clone();
        let camera = self.inner.camera_id();
        connection
            .executor()
            .spawn(
                async move {
                    notify_camera(task_connection.clone()).await;
                    match (&inner.backend, camera) {
                        (Backend::Camera(setup), Some(camera)) => {
                            let job = live::Job {
                                inner: &inner,
                                reporter: &reporter,
                                setup,
                                camera: &camera,
                                uid,
                                cancel: &cancel,
                            };
                            live::enroll(&job, id, &receiver).await;
                        }
                        // 그사이 카메라를 잃었다. 가짜 백엔드로 넘어가지 않는다
                        (Backend::Camera(_), None) => {
                            reporter.enroll("failed", 0.0, "ok", (0.0, 0.0)).await;
                        }
                        _ => run_enroll(&inner, &reporter, uid, id, &cancel, &receiver).await,
                    }
                    inner.finish(&reporter.session);
                    notify_camera(task_connection).await;
                },
                "enroll",
            )
            .detach();
        Ok(session)
    }

    /// 첫 번째 스캔 뒤 두 번째 스캔을 시작한다
    async fn continue_enroll(
        &self,
        session: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (_, owner) = caller(&header, connection).await?;
        self.owned_session(&session, &owner)?;
        let state = self.inner.state.lock().unwrap();
        if let Some(resume) = state
            .sessions
            .get(&session)
            .and_then(|found| found.resume.as_ref())
        {
            let _ = resume.try_send(());
        }
        Ok(())
    }

    async fn cancel_enroll(
        &self,
        session: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (_, owner) = caller(&header, connection).await?;
        self.owned_session(&session, &owner)?;
        self.cancel_session(&session);
        Ok(())
    }

    /// 추가 모습 하나를 지운다. 기본 모습은 DeleteAll로만 지운다
    async fn delete_appearance(
        &self,
        id: String,
        password: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (uid, _) = caller(&header, connection).await?;
        if id == "base" {
            return Err(Error::InvalidArgs(
                "the base appearance is removed with DeleteAll".into(),
            ));
        }
        let mut data = self.inner.store.load(uid);
        if !data
            .appearances
            .iter()
            .any(|appearance| appearance.id == id)
        {
            return Err(Error::NoSuchAppearance(id));
        }
        self.inner.check_password(uid, &password).await?;
        data.appearances.retain(|appearance| appearance.id != id);
        self.inner
            .store
            .save(uid, &data)
            .and_then(|()| self.inner.store.delete_features(uid, &id))
            .map_err(|err| Error::Failed(err.to_string()))
    }

    async fn delete_all(
        &self,
        password: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (uid, _) = caller(&header, connection).await?;
        self.inner.check_password(uid, &password).await?;
        self.inner
            .store
            .delete_all(uid)
            .map_err(|err| Error::Failed(err.to_string()))
    }

    /// 한 번 확인한다. `purpose`는 "test"(시스템 설정)나 "unlock"(잠금 화면)이다
    async fn start_verify(
        &self,
        purpose: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        self.inner.refresh().await;
        self.inner.available()?;
        if purpose != "test" && purpose != "unlock" {
            return Err(Error::InvalidArgs(format!("unknown purpose {purpose:?}")));
        }
        let (uid, owner) = caller(&header, connection).await?;
        verify_user(&self.inner, connection, uid, owner, purpose, None).await
    }

    /// sudo와 관리자 인증(polkit)의 PAM 모듈(face/pam)이 `user`의 얼굴을 한 번 확인한다. `purpose`는 "sudo"나 "admin".
    /// PAM은 root로 돌므로(sudo, polkit 도우미) root만 부를 수 있다. 결과는 부른 모듈에 VerifyStatus로, 그 사용자의
    /// 셸에 RequestStatus로 간다(확인 판, 관리자 인증 창의 얼굴 표시). 규칙(부팅 뒤, 48시간, 다섯 번)과 쓰는 곳 설정은
    /// StartVerify와 같다
    async fn start_verify_for(
        &self,
        user: String,
        purpose: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        let (caller_uid, owner) = caller(&header, connection).await?;
        if caller_uid != 0 {
            return Err(Error::AccessDenied(
                "only root may verify another user".into(),
            ));
        }
        if purpose != "sudo" && purpose != "admin" {
            return Err(Error::InvalidArgs(format!("unknown purpose {purpose:?}")));
        }
        let uid = pam::user_id(&user)
            .ok_or_else(|| Error::InvalidArgs(format!("no such user {user:?}")))?;
        self.inner.refresh().await;
        self.inner.available()?;
        let watchers: Vec<OwnedUniqueName> = self
            .inner
            .state
            .lock()
            .unwrap()
            .watchers
            .iter()
            .filter(|(_, watcher_uid)| *watcher_uid == uid)
            .map(|(name, _)| name.clone())
            .collect();
        verify_user(&self.inner, connection, uid, owner, purpose, Some(watchers)).await
    }

    /// PAM 모듈이 알린다: `user`가 방금 암호로 sudo나 관리자 인증을 통과했다. 규칙의 48시간 시계를 되돌린다.
    /// root만 부를 수 있다
    async fn note_password_for(
        &self,
        user: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (caller_uid, _) = caller(&header, connection).await?;
        if caller_uid != 0 {
            return Err(Error::AccessDenied(
                "only root may note another user's password".into(),
            ));
        }
        let uid = pam::user_id(&user)
            .ok_or_else(|| Error::InvalidArgs(format!("no such user {user:?}")))?;
        self.inner.rules(uid, Rules::password_used);
        Ok(())
    }

    async fn cancel_verify(
        &self,
        session: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (_, owner) = caller(&header, connection).await?;
        self.owned_session(&session, &owner)?;
        self.cancel_session(&session);
        Ok(())
    }

    /// 이 사용자가 방금 암호로 인증했다 (셸 시작, 암호로 푼 잠금 화면)
    async fn note_password(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (uid, _) = caller(&header, connection).await?;
        self.inner.rules(uid, Rules::password_used);
        Ok(())
    }

    /// 이 사용자에게 오는 다른 프로그램의 확인을 RequestStatus로 받는다 (셸의 확인 판)
    async fn watch_requests(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let (uid, owner) = caller(&header, connection).await?;
        let mut state = self.inner.state.lock().unwrap();
        if !state.watchers.iter().any(|(name, _)| name == &owner) {
            state.watchers.push((owner, uid));
        }
        Ok(())
    }

    /// 가짜 백엔드에만 있다: sudo나 관리자 인증이 얼굴을 묻는 것처럼 셸의 확인 판을 띄운다 (e2e, 화면 개발)
    async fn simulate_request(
        &self,
        purpose: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        if !matches!(self.inner.backend, Backend::Fake) {
            return Err(Error::Unavailable(
                "only the fake backend simulates requests".into(),
            ));
        }
        if purpose != "sudo" && purpose != "admin" {
            return Err(Error::InvalidArgs(format!("unknown purpose {purpose:?}")));
        }
        let (uid, owner) = caller(&header, connection).await?;
        self.inner.check_sleep(connection).await;
        let (session, cancel) = self.inner.begin("request", &purpose, &owner, None)?;
        if let Some(found) = self.inner.state.lock().unwrap().sessions.get_mut(&session) {
            found.detached = true;
        }
        let watchers: Vec<OwnedUniqueName> = self
            .inner
            .state
            .lock()
            .unwrap()
            .watchers
            .iter()
            .filter(|(_, watcher_uid)| *watcher_uid == uid)
            .map(|(name, _)| name.clone())
            .collect();
        let inner = self.inner.clone();
        let task_connection = connection.clone();
        let task_session = session.clone();
        connection
            .executor()
            .spawn(
                async move {
                    notify_camera(task_connection.clone()).await;
                    let send = |state: &'static str| {
                        let connection = task_connection.clone();
                        let watchers = watchers.clone();
                        let session = task_session.clone();
                        let purpose = purpose.clone();
                        async move {
                            for watcher in &watchers {
                                let _ = connection
                                    .emit_signal(
                                        Some(watcher.as_str()),
                                        OBJECT_PATH,
                                        INTERFACE,
                                        "RequestStatus",
                                        &(session.as_str(), purpose.as_str(), state),
                                    )
                                    .await;
                            }
                        }
                    };
                    send("scanning").await;
                    let start = Instant::now();
                    while start.elapsed() < fake::VERIFY_FOR * 2 && !cancel.load(Ordering::SeqCst) {
                        Timer::after(fake::TICK).await;
                    }
                    let outcome = match fake::script().verify.as_deref() {
                        Some("no-match") => "no-match",
                        Some("dark") => "dark",
                        _ => "match",
                    };
                    send(outcome).await;
                    inner.finish(&task_session);
                    notify_camera(task_connection).await;
                },
                "request",
            )
            .detach();
        Ok(session)
    }
}

/// `uid`의 얼굴을 한 번 확인한다 (StartVerify, StartVerifyFor). VerifyStatus는 `owner`에 가고, `requests`가 있으면
/// 그 셸들에도 RequestStatus로 간다
async fn verify_user(
    inner: &Arc<Inner>,
    connection: &Connection,
    uid: u32,
    owner: OwnedUniqueName,
    purpose: String,
    requests: Option<Vec<OwnedUniqueName>>,
) -> Result<String, Error> {
    let data = inner.store.load(uid);
    if !data.enrolled() {
        return Err(Error::NotEnrolled("no face is enrolled".into()));
    }
    // 시험은 무엇도 풀지 않으므로 규칙을 보지 않고 실패도 세지 않는다
    let counts = purpose != "test";
    if counts && data.usage.get(&purpose) == Some(false) {
        return Err(Error::Unavailable(format!(
            "face recognition is off for {purpose}"
        )));
    }
    let required = if counts {
        inner.rules(uid, |rules| rules.password_required())
    } else {
        None
    };
    if let Some(reason) = required {
        // 카메라를 켜지 않고 암호를 받으라고 한다
        let mut state = inner.state.lock().unwrap();
        state.next += 1;
        let session = format!("verify-{}", state.next);
        drop(state);
        let reporter = Reporter {
            connection: connection.clone(),
            owner,
            session: session.clone(),
            requests: None,
        };
        connection
            .executor()
            .spawn(
                async move { reporter.verify("password-required", reason, 0.0).await },
                "verify",
            )
            .detach();
        return Ok(session);
    }
    inner.check_sleep(connection).await;
    let (session, cancel) = inner.begin("verify", &purpose, &owner, None)?;
    let reporter = Reporter {
        connection: connection.clone(),
        owner,
        session: session.clone(),
        requests: requests.map(|watchers| (purpose.clone(), watchers)),
    };
    let inner = inner.clone();
    let task_connection = connection.clone();
    let camera = inner.camera_id();
    connection
        .executor()
        .spawn(
            async move {
                notify_camera(task_connection.clone()).await;
                match (&inner.backend, camera) {
                    (Backend::Camera(setup), Some(camera)) => {
                        let job = live::Job {
                            inner: &inner,
                            reporter: &reporter,
                            setup,
                            camera: &camera,
                            uid,
                            cancel: &cancel,
                        };
                        live::verify(&job, &purpose, counts).await;
                    }
                    // 그사이 카메라를 잃었다. 가짜 백엔드로 넘어가지 않는다
                    (Backend::Camera(_), None) => reporter.verify("no-match", "", 0.0).await,
                    _ => run_verify(&inner, &reporter, uid, counts, &cancel).await,
                }
                inner.finish(&reporter.session);
                notify_camera(task_connection).await;
            },
            "verify",
        )
        .detach();
    Ok(session)
}

/// 가짜 등록의 시간표: 위치 맞추기 → 정면 → 고개 돌리기 → 쉼 → 고개 돌리기 → 끝
async fn run_enroll(
    inner: &Inner,
    reporter: &Reporter,
    uid: u32,
    id: String,
    cancel: &AtomicBool,
    resume: &async_channel::Receiver<()>,
) {
    let script = fake::script();
    let problem = script.enroll.as_deref().filter(|problem| *problem != "ok");
    let cancelled = || cancel.load(Ordering::SeqCst);
    let start = Instant::now();
    loop {
        if cancelled() {
            reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
            return;
        }
        let elapsed = start.elapsed();
        let hint = fake::position_hint(elapsed, problem);
        reporter.enroll("position", 0.0, hint, (0.0, 0.0)).await;
        if problem.is_some() {
            if elapsed >= fake::PROBLEM_LIMIT {
                reporter.enroll("failed", 0.0, hint, (0.0, 0.0)).await;
                return;
            }
        } else if elapsed >= fake::POSITION_FOR {
            break;
        }
        Timer::after(fake::TICK).await;
    }
    let front = Instant::now();
    while front.elapsed() < fake::FRONT_FOR {
        if cancelled() {
            reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
            return;
        }
        reporter.enroll("front", 0.0, "ok", (0.0, 0.0)).await;
        Timer::after(fake::TICK).await;
    }
    if !turn(reporter, "turn1", cancel).await {
        reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
        return;
    }
    reporter.enroll("pause", 1.0, "ok", (0.0, 0.0)).await;
    let pause = Instant::now();
    loop {
        if cancelled() {
            reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
            return;
        }
        if resume.try_recv().is_ok() {
            break;
        }
        if pause.elapsed() >= fake::PAUSE_LIMIT {
            reporter.enroll("failed", 0.0, "ok", (0.0, 0.0)).await;
            return;
        }
        Timer::after(fake::TICK).await;
    }
    if !turn(reporter, "turn2", cancel).await {
        reporter.enroll("cancelled", 0.0, "ok", (0.0, 0.0)).await;
        return;
    }
    let mut data = inner.store.load(uid);
    data.add(id);
    match inner.store.save(uid, &data) {
        Ok(()) => reporter.enroll("done", 1.0, "ok", (0.0, 0.0)).await,
        Err(err) => {
            eprintln!("buntos-faced: cannot store the appearance of uid {uid}: {err}");
            reporter.enroll("failed", 1.0, "ok", (0.0, 0.0)).await;
        }
    }
}

/// 고개를 한 바퀴 돌리는 동안 채운 몫과 고개 방향을 낸다. 그만두면 false
async fn turn(reporter: &Reporter, step: &str, cancel: &AtomicBool) -> bool {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let progress = (start.elapsed().as_secs_f64() / fake::TURN_FOR.as_secs_f64()).min(1.0);
        reporter
            .enroll(step, progress, "ok", fake::turn_pose(progress))
            .await;
        if progress >= 1.0 {
            return true;
        }
        Timer::after(fake::TICK).await;
    }
}

/// 가짜 확인: 잠시 살핀 뒤 시간표의 결과를 낸다
async fn run_verify(
    inner: &Inner,
    reporter: &Reporter,
    uid: u32,
    counts: bool,
    cancel: &AtomicBool,
) {
    reporter.verify("scanning", "", 0.0).await;
    let start = Instant::now();
    while start.elapsed() < fake::VERIFY_FOR {
        if cancel.load(Ordering::SeqCst) {
            reporter.verify("cancelled", "", 0.0).await;
            return;
        }
        Timer::after(fake::TICK).await;
    }
    let seconds = start.elapsed().as_secs_f64();
    match fake::script().verify.as_deref() {
        Some("no-match") => {
            if counts {
                inner.rules(uid, Rules::failed);
            }
            reporter.verify("no-match", "", seconds).await;
        }
        Some("dark") => reporter.verify("dark", "", seconds).await,
        _ => {
            if counts {
                inner.rules(uid, Rules::succeeded);
            }
            reporter.verify("match", "base", seconds).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_that_leaves_loses_its_work() {
        let dir = std::env::temp_dir().join(format!("buntos-faced-test-{}", std::process::id()));
        let face = Face::new(Backend::Fake, Store::new(dir.to_str().unwrap()));
        let owner = OwnedUniqueName::try_from(":1.42").unwrap();
        let other = OwnedUniqueName::try_from(":1.43").unwrap();
        let (_, cancel) = face.inner.begin("verify", "unlock", &owner, None).unwrap();
        face.inner
            .state
            .lock()
            .unwrap()
            .watchers
            .push((owner.clone(), 1000));
        face.inner
            .state
            .lock()
            .unwrap()
            .watchers
            .push((other.clone(), 1000));

        face.client_left(":1.43");
        assert!(!cancel.load(Ordering::SeqCst));
        face.client_left(":1.42");
        assert!(cancel.load(Ordering::SeqCst));
        let state = face.inner.state.lock().unwrap();
        assert_eq!(state.watchers.len(), 0);
    }

    #[test]
    fn going_to_sleep_stops_the_camera_work_and_refuses_new_work() {
        let dir = std::env::temp_dir().join(format!("buntos-faced-test-s-{}", std::process::id()));
        let face = Face::new(Backend::Fake, Store::new(dir.to_str().unwrap()));
        let owner = OwnedUniqueName::try_from(":1.60").unwrap();
        let (session, cancel) = face.inner.begin("verify", "unlock", &owner, None).unwrap();
        assert!(!face.camera_free());

        face.prepare_for_sleep(true);
        assert!(
            cancel.load(Ordering::SeqCst),
            "the running check is told to stop"
        );
        face.inner.finish(&session);
        assert!(face.camera_free());
        assert!(matches!(
            face.inner.begin("verify", "unlock", &owner, None),
            Err(Error::Busy(_))
        ));

        face.prepare_for_sleep(false);
        assert!(face.inner.begin("verify", "unlock", &owner, None).is_ok());
    }

    #[test]
    fn a_simulated_request_outlives_the_tool_that_asked() {
        let dir = std::env::temp_dir().join(format!("buntos-faced-test-d-{}", std::process::id()));
        let face = Face::new(Backend::Fake, Store::new(dir.to_str().unwrap()));
        let owner = OwnedUniqueName::try_from(":1.50").unwrap();
        let (session, cancel) = face.inner.begin("request", "sudo", &owner, None).unwrap();
        face.inner
            .state
            .lock()
            .unwrap()
            .sessions
            .get_mut(&session)
            .unwrap()
            .detached = true;

        face.client_left(":1.50");
        assert!(!cancel.load(Ordering::SeqCst));
    }
}
