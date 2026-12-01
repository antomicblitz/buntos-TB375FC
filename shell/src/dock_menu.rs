// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Dock 앱 아이콘의 단축 메뉴 (macOS 26의 Dock 메뉴). 오른쪽 단추나 길게 누르기로 아이콘 위에 연다(dock.rs).
//!
//! - 새 창: 실행 중인 앱이 새 창을 열 길을 알릴 때만 보인다. 앱이 D-Bus로 내보내는 동작(GApplication의
//!   `new-window`, 메뉴 막대의 새 창과 같다), .desktop 파일의 `new-window` 동작(Firefox 등) 차례로 찾고,
//!   터미널(`TerminalEmulator`)은 한 번 더 실행하면 창이 하나 더 뜬다(foot)
//! - 옵션 ▸ Dock에 유지: 실행 중인 앱에서 고정을 켜고 끈다(체크 표시). 실행 중이 아닌 고정 앱은 Dock에서 제거다
//! - 종료(실행 중) 또는 열기(실행 중이 아님)
//!
//! macOS는 맨 위에 그 앱의 창 제목들을 늘어놓는데, 창 제목은 대개 앱 이름이라 넣지 않는다. 앱 이름은 아이콘을
//! 가리키면 뜨는 도움말로 충분하다(사용자, 2026-12-01). 로그인 시 열기, Finder에서 보기, 모든 윈도우 보기, 가리기는
//! 아직 없다(디자인 스펙 15장)

use std::rc::Rc;

use bunt_i18n::Translations;
use gtk4::{self as gtk, gio, prelude::*};

use crate::toplevels::{Toplevel, Toplevels};

/// 메뉴 동작 이름의 앞부분
pub const ACTIONS: &str = "dock-app";

/// 메뉴를 연 앱
pub struct Target {
    /// 설치된 앱. 없으면(.desktop 파일 없이 띄운 프로그램) 고정할 수도 새로 열 수도 없다
    pub info: Option<gio_unix::DesktopAppInfo>,
    /// 고정 칸에 있는지
    pub pinned: bool,
    /// 이 앱의 창들. 비었으면 실행 중이 아니다
    pub windows: Vec<Toplevel>,
}

/// 메뉴가 Dock에 부탁하는 일
pub struct Requests {
    /// 고정을 켜거나(true) 끈다(false)
    pub keep: Box<dyn Fn(bool)>,
    /// 앱을 실행한다
    pub launch: Box<dyn Fn()>,
}

/// 새 창을 여는 길
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewWindow {
    /// .desktop 파일의 `new-window` 동작
    DesktopAction,
    /// 한 번 더 실행한다 (터미널)
    Launch,
}

/// .desktop 파일만 보고 정하는 새 창 길. 없으면 앱이 D-Bus로 내보내는 동작을 기다린다
fn new_window_from_file(actions: &[String], categories: Option<&str>) -> Option<NewWindow> {
    if actions.iter().any(|action| action == "new-window") {
        return Some(NewWindow::DesktopAction);
    }
    let terminal = categories.is_some_and(|categories| {
        categories
            .split(';')
            .any(|category| category == "TerminalEmulator")
    });
    terminal.then_some(NewWindow::Launch)
}

/// GApplication은 앱 ID를 버스 이름으로 쓰고, 동작을 앱 ID에서 만든 경로에 내보낸다 (appmenu.rs와 같다)
fn remote_actions(app_id: &str) -> Option<gio::DBusActionGroup> {
    if !gio::Application::id_is_valid(app_id) {
        return None;
    }
    let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let path = format!("/{}", app_id.replace('.', "/").replace('-', "_"));
    Some(gio::DBusActionGroup::get(&connection, Some(app_id), &path))
}

/// 메뉴 모델과 그 동작들. 앱이 내보내는 새 창 동작은 나중에 도착하므로 도착하면 메뉴에 더한다
pub fn build(
    tr: &Translations,
    target: Target,
    toplevels: Option<&Toplevels>,
    requests: Requests,
) -> (gio::Menu, gio::SimpleActionGroup) {
    let menu = gio::Menu::new();
    let group = gio::SimpleActionGroup::new();
    let running = !target.windows.is_empty();
    let requests = Rc::new(requests);

    // 새 창: 실행 중일 때만. 자리를 먼저 만들어 두고 길을 알면 항목을 넣는다
    let new_section = gio::Menu::new();
    menu.append_section(None, &new_section);
    let new_label = tr.get("app-menu-new-window");
    let new_item = format!("{ACTIONS}.new-window");
    let remote = target
        .windows
        .first()
        .and_then(|window| remote_actions(&window.app_id));
    if running && let Some(info) = &target.info {
        let actions: Vec<String> = info.list_actions().iter().map(|a| a.to_string()).collect();
        let categories = info.categories();
        match new_window_from_file(&actions, categories.as_deref()) {
            Some(way) => {
                new_section.append(Some(&new_label), Some(&new_item));
                let (info, requests) = (info.clone(), requests.clone());
                let action = gio::SimpleAction::new("new-window", None);
                action.connect_activate(move |_, _| match way {
                    NewWindow::DesktopAction => {
                        let context = gtk::gdk::Display::default()
                            .map(|display| display.app_launch_context());
                        info.launch_action("new-window", context.as_ref());
                    }
                    NewWindow::Launch => (requests.launch)(),
                });
                group.add_action(&action);
            }
            None => {
                if let Some(remote) = &remote {
                    let action = gio::SimpleAction::new("new-window", None);
                    let activate = remote.clone();
                    action.connect_activate(move |_, _| {
                        activate.activate_action("new-window", None);
                    });
                    group.add_action(&action);
                    let section = new_section.clone();
                    let add = move |actions: &gio::DBusActionGroup| {
                        if actions.has_action("new-window") && section.n_items() == 0 {
                            section.append(Some(&new_label), Some(&new_item));
                        }
                    };
                    add(remote);
                    remote.connect_action_added(Some("new-window"), move |actions, _| add(actions));
                    // 목록을 청해야 도착한다
                    remote.list_actions();
                }
            }
        }
    }

    // 옵션 ▸ Dock에 유지 / Dock에서 제거 (설치된 앱만)
    if target.info.is_some() {
        let options = gio::Menu::new();
        if running {
            options.append(
                Some(&tr.get("dock-menu-keep")),
                Some(&format!("{ACTIONS}.keep")),
            );
            let action = gio::SimpleAction::new_stateful("keep", None, &target.pinned.to_variant());
            let requests = requests.clone();
            action.connect_activate(move |action, _| {
                let keep = !action
                    .state()
                    .and_then(|state| state.get::<bool>())
                    .unwrap_or(false);
                action.set_state(&keep.to_variant());
                (requests.keep)(keep);
            });
            group.add_action(&action);
        } else {
            options.append(
                Some(&tr.get("dock-menu-remove")),
                Some(&format!("{ACTIONS}.remove")),
            );
            let action = gio::SimpleAction::new("remove", None);
            let requests = requests.clone();
            action.connect_activate(move |_, _| (requests.keep)(false));
            group.add_action(&action);
        }
        let section = gio::Menu::new();
        section.append_submenu(Some(&tr.get("dock-menu-options")), &options);
        menu.append_section(None, &section);
    }

    // 종료(실행 중) / 열기
    let last = gio::Menu::new();
    if running {
        last.append(
            Some(&tr.get("dock-menu-quit")),
            Some(&format!("{ACTIONS}.quit")),
        );
        let action = gio::SimpleAction::new("quit", None);
        let ids: Vec<String> = {
            let mut ids: Vec<String> = Vec::new();
            for window in &target.windows {
                if !ids.contains(&window.app_id) {
                    ids.push(window.app_id.clone());
                }
            }
            ids
        };
        let toplevels = toplevels.cloned();
        let remote = remote.clone();
        action.connect_activate(move |_, _| {
            // 종료 동작을 내보내는 앱은 그 동작으로, 아니면 창을 모두 닫아 끝낸다 (메뉴 막대의 종료와 같다)
            match &remote {
                Some(remote) if remote.has_action("quit") => remote.activate_action("quit", None),
                _ => {
                    if let Some(toplevels) = &toplevels {
                        for id in &ids {
                            toplevels.close_app(id);
                        }
                    }
                }
            }
        });
        group.add_action(&action);
    } else if target.info.is_some() {
        last.append(
            Some(&tr.get("dock-menu-open")),
            Some(&format!("{ACTIONS}.open")),
        );
        let action = gio::SimpleAction::new("open", None);
        let requests = requests.clone();
        action.connect_activate(move |_, _| (requests.launch)());
        group.add_action(&action);
    }
    menu.append_section(None, &last);
    (menu, group)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_action_or_a_terminal_opens_a_new_window() {
        let actions =
            |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        // Firefox: .desktop 파일의 new-window 동작
        assert_eq!(
            new_window_from_file(
                &actions(&["new-window", "new-private-window"]),
                Some("Network;WebBrowser;")
            ),
            Some(NewWindow::DesktopAction)
        );
        // foot: 터미널은 한 번 더 실행하면 창이 하나 더 뜬다
        assert_eq!(
            new_window_from_file(&[], Some("System;TerminalEmulator;")),
            Some(NewWindow::Launch)
        );
        // 그 밖의 앱은 D-Bus로 내보내는 동작을 기다린다 (없으면 메뉴에 새 창이 없다)
        assert_eq!(new_window_from_file(&[], Some("GNOME;GTK;Utility;")), None);
        assert_eq!(
            new_window_from_file(&actions(&["new-document"]), None),
            None
        );
    }
}
