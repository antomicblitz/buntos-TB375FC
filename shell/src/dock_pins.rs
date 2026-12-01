// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Dock에 유지한 앱(구분선 앞의 앱)의 목록. macOS처럼 사람이 단축 메뉴(옵션 ▸ Dock에 유지, Dock에서 제거)와 끌어
//! 놓기로 더하고 빼고 옮긴다(dock.rs). 셸 설정의 `dock-apps`에 차례대로 적는다. 비어 있으면(바꾼 적이 없으면)
//! shell.toml의 기본 목록이다. 모든 앱 단추(셸에 들어 있는 항목)는 [`APPS`]로 적는다

use gtk4::{gio, prelude::*};

use crate::config::{Builtin, DockItem};

/// 셸 설정 키 (data/org.buntos.shell.gschema.xml)
pub const KEY: &str = "dock-apps";
/// 모든 앱 단추를 목록에 적는 이름
const APPS: &str = "builtin:apps";

/// Dock의 고정 칸 하나
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    /// 모든 앱 단추
    Apps,
    /// 설치된 앱 (.desktop 파일 ID)
    App(String),
}

impl Pin {
    fn parse(entry: &str) -> Option<Self> {
        match entry {
            APPS => Some(Self::Apps),
            id if id.ends_with(".desktop") => Some(Self::App(id.to_owned())),
            _ => None,
        }
    }

    fn entry(&self) -> &str {
        match self {
            Self::Apps => APPS,
            Self::App(id) => id,
        }
    }

    /// 이 칸이 그 앱(.desktop 파일 ID)인지
    pub fn is(&self, id: &str) -> bool {
        matches!(self, Self::App(app) if app == id)
    }
}

/// shell.toml의 기본 목록
pub fn defaults(items: &[DockItem]) -> Vec<Pin> {
    items
        .iter()
        .map(|item| match item {
            DockItem::App { app, .. } => Pin::App(app.clone()),
            DockItem::Builtin {
                builtin: Builtin::Apps,
                ..
            } => Pin::Apps,
        })
        .collect()
}

/// 적어 둔 목록. 바꾼 적이 없으면(비어 있으면) 기본 목록이다. 모르는 이름과 겹친 앱은 버린다. 모든 앱 단추는 단축
/// 메뉴도 끌기도 없어 빠질 수 없지만, 손으로 고친 목록에 없으면 기본 목록의 자리에 되살린다
pub fn read(saved: &[String], defaults: &[Pin]) -> Vec<Pin> {
    if saved.is_empty() {
        return defaults.to_vec();
    }
    let mut pins: Vec<Pin> = Vec::new();
    for pin in saved.iter().filter_map(|entry| Pin::parse(entry)) {
        if !pins.contains(&pin) {
            pins.push(pin);
        }
    }
    if !pins.contains(&Pin::Apps) && defaults.contains(&Pin::Apps) {
        let at = defaults
            .iter()
            .position(|pin| *pin == Pin::Apps)
            .unwrap_or(0)
            .min(pins.len());
        pins.insert(at, Pin::Apps);
    }
    pins
}

/// 셸 설정에서 읽는다. 설정 스키마가 없으면(이미지 밖의 개발 환경) 기본 목록이다
pub fn load(settings: Option<&gio::Settings>, defaults: &[Pin]) -> Vec<Pin> {
    let saved: Vec<String> = settings
        .map(|settings| settings.strv(KEY).iter().map(|s| s.to_string()).collect())
        .unwrap_or_default();
    read(&saved, defaults)
}

/// 목록 전체를 적는다
pub fn save(settings: &gio::Settings, pins: &[Pin]) {
    let entries: Vec<&str> = pins.iter().map(Pin::entry).collect();
    if let Err(err) = settings.set_strv(KEY, entries.as_slice()) {
        eprintln!("bunt-shell: could not save the Dock apps: {err}");
    }
}

/// 그 앱이 고정 칸에 있는지
pub fn contains(pins: &[Pin], id: &str) -> bool {
    pins.iter().any(|pin| pin.is(id))
}

/// 그 앱(.desktop 파일 ID)을 `index` 자리에 둔다. 없으면 더하고 있으면 옮긴다. `index`는 그 앱을 뺀 목록에서의
/// 자리다(끌 때는 끄는 앱이 빈칸으로 비어 있다). 목록 길이보다 크면 끝에 둔다
pub fn place(pins: &[Pin], id: &str, index: usize) -> Vec<Pin> {
    let mut placed = remove(pins, id);
    let at = index.min(placed.len());
    placed.insert(at, Pin::App(id.to_owned()));
    placed
}

/// 그 앱을 뺀다
pub fn remove(pins: &[Pin], id: &str) -> Vec<Pin> {
    pins.iter().filter(|pin| !pin.is(id)).cloned().collect()
}

/// 끌어 놓을 자리를 목록의 자리로 바꾼다. `shown`은 Dock에 보이는 고정 칸(끄는 앱 빼고, 설치되지 않아 건너뛴 앱도
/// 빼고)이고 `gap`은 그 가운데 몇 번째 앞에 놓는지다. 보이지 않는 칸이 섞여 있어도 오른쪽 이웃 앞에 놓는다
pub fn index_for_gap(pins: &[Pin], id: &str, shown: &[Pin], gap: usize) -> usize {
    let others = remove(pins, id);
    match shown.get(gap) {
        Some(next) => others
            .iter()
            .position(|pin| pin == next)
            .unwrap_or(others.len()),
        None => match shown.last() {
            Some(last) => others
                .iter()
                .position(|pin| pin == last)
                .map_or(others.len(), |at| at + 1),
            None => others.len(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<Pin> {
        entries
            .iter()
            .map(|entry| Pin::parse(entry).unwrap())
            .collect()
    }

    #[test]
    fn the_default_list_comes_from_shell_toml() {
        let config: crate::config::Config =
            toml::from_str(include_str!("../data/shell.toml")).unwrap();
        let pins = defaults(&config.dock.items);
        assert!(pins.contains(&Pin::Apps));
        assert!(contains(&pins, "foot.desktop"));
        // 바꾼 적이 없으면 기본 목록 그대로다
        assert_eq!(read(&[], &pins), pins);
    }

    #[test]
    fn a_saved_list_drops_unknown_entries_and_duplicates() {
        let defaults = list(&["a.desktop", "builtin:apps", "b.desktop"]);
        let saved: Vec<String> = [
            "b.desktop",
            "builtin:apps",
            "nonsense",
            "b.desktop",
            "c.desktop",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            read(&saved, &defaults),
            list(&["b.desktop", "builtin:apps", "c.desktop"])
        );
    }

    #[test]
    fn the_apps_button_comes_back_where_the_defaults_put_it() {
        let defaults = list(&["a.desktop", "builtin:apps", "b.desktop"]);
        let saved: Vec<String> = ["x.desktop", "y.desktop", "z.desktop"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            read(&saved, &defaults),
            list(&["x.desktop", "builtin:apps", "y.desktop", "z.desktop"])
        );
    }

    #[test]
    fn placing_adds_or_moves_an_app() {
        let pins = list(&["a.desktop", "builtin:apps", "b.desktop"]);
        // 실행 중인 앱을 고정 칸 끝에 더한다 (옵션 ▸ Dock에 유지)
        assert_eq!(
            place(&pins, "c.desktop", pins.len()),
            list(&["a.desktop", "builtin:apps", "b.desktop", "c.desktop"])
        );
        // 끌어다 맨 앞에 놓는다
        assert_eq!(
            place(&pins, "c.desktop", 0),
            list(&["c.desktop", "a.desktop", "builtin:apps", "b.desktop"])
        );
        // 있던 앱을 옮긴다: 자리는 그 앱을 뺀 목록에서 센다
        assert_eq!(
            place(&pins, "a.desktop", 2),
            list(&["builtin:apps", "b.desktop", "a.desktop"])
        );
        assert_eq!(place(&pins, "b.desktop", 99), pins);
    }

    #[test]
    fn removing_keeps_the_rest_in_order() {
        let pins = list(&["a.desktop", "builtin:apps", "b.desktop"]);
        assert_eq!(
            remove(&pins, "a.desktop"),
            list(&["builtin:apps", "b.desktop"])
        );
        assert_eq!(remove(&pins, "zzz.desktop"), pins);
        assert!(!contains(&remove(&pins, "b.desktop"), "b.desktop"));
    }

    #[test]
    fn a_gap_between_shown_icons_finds_its_place_in_the_list() {
        // 설치되지 않은 x는 보이지 않는다. 보이는 것은 a, 앱, b
        let pins = list(&["a.desktop", "x.desktop", "builtin:apps", "b.desktop"]);
        let shown = list(&["a.desktop", "builtin:apps", "b.desktop"]);
        // a와 앱 단추 사이: 앱 단추 앞이다 (x 뒤)
        assert_eq!(index_for_gap(&pins, "c.desktop", &shown, 1), 2);
        assert_eq!(
            place(
                &pins,
                "c.desktop",
                index_for_gap(&pins, "c.desktop", &shown, 1)
            ),
            list(&[
                "a.desktop",
                "x.desktop",
                "c.desktop",
                "builtin:apps",
                "b.desktop"
            ])
        );
        // 맨 앞, 맨 끝
        assert_eq!(index_for_gap(&pins, "c.desktop", &shown, 0), 0);
        assert_eq!(index_for_gap(&pins, "c.desktop", &shown, 3), 4);
        // 끄는 앱(a)은 빈칸이 되어 보이는 목록에서 빠진다
        let shown = list(&["builtin:apps", "b.desktop"]);
        assert_eq!(index_for_gap(&pins, "a.desktop", &shown, 2), 3);
        assert_eq!(
            place(
                &pins,
                "a.desktop",
                index_for_gap(&pins, "a.desktop", &shown, 2)
            ),
            list(&["x.desktop", "builtin:apps", "b.desktop", "a.desktop"])
        );
        // 보이는 칸이 없으면 끝이다
        assert_eq!(index_for_gap(&[], "a.desktop", &[], 0), 0);
    }
}
