// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 사용자마다 등록한 모습과 쓰는 곳: `/var/lib/buntos-face/<uid>/face.toml` (폴더 0700, 파일 0600, root만 읽는다).
//! 얼굴 사진과 프레임은 두지 않는다. 카메라 백엔드는 모습마다 얼굴 특징을 같은 폴더의 `<모습 ID>.features`에 둔다
//! (1단계 시험 도구와 같은 형식: 작은 끝 u32 "BFP1", 길이 128, 개수, 그다음 f32 특징들).

use std::{
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::verify::FEATURE_DIM;

/// 특징 파일의 머리 ("BFP1")
const FEATURE_MAGIC: u32 = 0x3150_4642;
/// 모습 하나에 두는 특징의 상한
const MAX_FEATURES: usize = 64;

use serde::{Deserialize, Serialize};

/// 기본 모습 말고 더 둘 수 있는 모습의 수
pub const MAX_EXTRAS: usize = 3;

/// 얼굴 인식을 쓰는 곳
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Usage {
    pub unlock: bool,
    pub sudo: bool,
    /// 관리자 인증(polkit). 켜면 모든 관리자 작업을 얼굴로 허락하므로 처음에는 끈다(ADR-016의 정할 것 5)
    pub admin: bool,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            unlock: true,
            sudo: true,
            admin: false,
        }
    }
}

impl Usage {
    pub fn get(&self, purpose: &str) -> Option<bool> {
        match purpose {
            "unlock" => Some(self.unlock),
            "sudo" => Some(self.sudo),
            "admin" => Some(self.admin),
            _ => None,
        }
    }

    pub fn set(&mut self, purpose: &str, enabled: bool) -> bool {
        let slot = match purpose {
            "unlock" => &mut self.unlock,
            "sudo" => &mut self.sudo,
            "admin" => &mut self.admin,
            _ => return false,
        };
        *slot = enabled;
        true
    }
}

/// 등록한 모습 하나
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Appearance {
    /// "base" 또는 "extra-1"~"extra-3"
    pub id: String,
    /// "base" 또는 "extra"
    pub kind: String,
    /// 등록한 때 (유닉스 초)
    pub created: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct UserData {
    #[serde(default)]
    pub usage: Usage,
    #[serde(default, rename = "appearance")]
    pub appearances: Vec<Appearance>,
}

impl UserData {
    pub fn enrolled(&self) -> bool {
        self.appearances
            .iter()
            .any(|appearance| appearance.kind == "base")
    }

    pub fn extras(&self) -> usize {
        self.appearances
            .iter()
            .filter(|appearance| appearance.kind == "extra")
            .count()
    }

    /// 새 모습의 ID. 기본 모습은 "base", 추가 모습은 비어 있는 가장 작은 "extra-N"이다. 둘 수 없으면 None
    pub fn next_id(&self, alternate: bool) -> Option<String> {
        if !alternate {
            return (!self.enrolled()).then(|| "base".to_owned());
        }
        if !self.enrolled() || self.extras() >= MAX_EXTRAS {
            return None;
        }
        (1..=MAX_EXTRAS).map(|n| format!("extra-{n}")).find(|id| {
            self.appearances
                .iter()
                .all(|appearance| &appearance.id != id)
        })
    }

    pub fn add(&mut self, id: String) {
        let kind = if id == "base" { "base" } else { "extra" };
        self.appearances.push(Appearance {
            id,
            kind: kind.to_owned(),
            created: now(),
        });
    }
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: &str) -> Self {
        Self {
            dir: PathBuf::from(dir),
        }
    }

    fn user_dir(&self, uid: u32) -> PathBuf {
        self.dir.join(uid.to_string())
    }

    pub fn load(&self, uid: u32) -> UserData {
        let path = self.user_dir(uid).join("face.toml");
        match fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                eprintln!("buntos-faced: {}: {err}", path.display());
                UserData::default()
            }),
            Err(_) => UserData::default(),
        }
    }

    pub fn save(&self, uid: u32, data: &UserData) -> io::Result<()> {
        let text = toml::to_string(data).map_err(io::Error::other)?;
        self.write(uid, "face.toml", text.as_bytes())
    }

    /// 사용자 폴더(0700)에 파일 하나(0600)를 통째로 바꿔 쓴다
    fn write(&self, uid: u32, name: &str, bytes: &[u8]) -> io::Result<()> {
        let dir = self.user_dir(uid);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let temporary = dir.join(format!("{name}.tmp"));
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        fs::rename(&temporary, dir.join(name))
    }

    fn features_path(&self, uid: u32, id: &str) -> PathBuf {
        self.user_dir(uid).join(format!("{id}.features"))
    }

    /// 모습 하나의 얼굴 특징을 둔다
    pub fn save_features(&self, uid: u32, id: &str, features: &[Vec<f32>]) -> io::Result<()> {
        if features.is_empty()
            || features.len() > MAX_FEATURES
            || features.iter().any(|feature| feature.len() != FEATURE_DIM)
        {
            return Err(io::Error::other("bad face features"));
        }
        let mut bytes = Vec::with_capacity(12 + features.len() * FEATURE_DIM * 4);
        for head in [FEATURE_MAGIC, FEATURE_DIM as u32, features.len() as u32] {
            bytes.extend_from_slice(&head.to_le_bytes());
        }
        for value in features.iter().flatten() {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        self.write(uid, &format!("{id}.features"), &bytes)
    }

    /// 등록한 모습마다 (ID, 얼굴 특징들). 특징 파일이 없거나 읽지 못한 모습은 뺀다(가짜 백엔드로 등록한 모습)
    pub fn load_features(&self, uid: u32) -> Vec<(String, Vec<Vec<f32>>)> {
        self.load(uid)
            .appearances
            .into_iter()
            .filter_map(|appearance| {
                let path = self.features_path(uid, &appearance.id);
                match read_features(&path) {
                    Ok(features) => Some((appearance.id, features)),
                    Err(err) => {
                        if err.kind() != io::ErrorKind::NotFound {
                            eprintln!("buntos-faced: {}: {err}", path.display());
                        }
                        None
                    }
                }
            })
            .collect()
    }

    /// 모습 하나의 얼굴 특징을 지운다
    pub fn delete_features(&self, uid: u32, id: &str) -> io::Result<()> {
        match fs::remove_file(self.features_path(uid, id)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// 그 사용자의 모습과 설정을 모두 지운다
    pub fn delete_all(&self, uid: u32) -> io::Result<()> {
        match fs::remove_dir_all(self.user_dir(uid)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn read_features(path: &Path) -> io::Result<Vec<Vec<f32>>> {
    let bytes = fs::read(path)?;
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    let bad = || io::Error::other("not a face features file");
    let (magic, dim, count) = (
        word(0).ok_or_else(bad)?,
        word(4).ok_or_else(bad)?,
        word(8).ok_or_else(bad)? as usize,
    );
    if magic != FEATURE_MAGIC
        || dim as usize != FEATURE_DIM
        || count == 0
        || count > MAX_FEATURES
        || bytes.len() != 12 + count * FEATURE_DIM * 4
    {
        return Err(bad());
    }
    Ok(bytes[12..]
        .as_chunks::<{ FEATURE_DIM * 4 }>()
        .0
        .iter()
        .map(|feature| {
            feature
                .as_chunks::<4>()
                .0
                .iter()
                .map(|value| f32::from_le_bytes(*value))
                .collect()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearances_take_the_lowest_free_slot_up_to_three_extras() {
        let mut data = UserData::default();
        assert_eq!(data.next_id(true), None, "no extra before the base");
        assert_eq!(data.next_id(false).as_deref(), Some("base"));
        data.add("base".into());
        assert_eq!(data.next_id(false), None, "one base only");
        for expected in ["extra-1", "extra-2", "extra-3"] {
            let id = data.next_id(true).unwrap();
            assert_eq!(id, expected);
            data.add(id);
        }
        assert_eq!(data.next_id(true), None, "three extras at most");
        data.appearances
            .retain(|appearance| appearance.id != "extra-2");
        assert_eq!(data.next_id(true).as_deref(), Some("extra-2"));
    }

    #[test]
    fn the_file_round_trips_and_keeps_the_usage() {
        let dir = std::env::temp_dir().join(format!("buntos-faced-test-{}", std::process::id()));
        let store = Store::new(dir.to_str().unwrap());
        let mut data = UserData::default();
        data.add("base".into());
        data.usage.set("admin", true);
        store.save(1000, &data).unwrap();
        assert_eq!(store.load(1000), data);
        store.delete_all(1000).unwrap();
        assert_eq!(store.load(1000), UserData::default());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn features_round_trip_per_appearance() {
        let dir = std::env::temp_dir().join(format!("buntos-faced-test-f-{}", std::process::id()));
        let store = Store::new(dir.to_str().unwrap());
        let mut data = UserData::default();
        data.add("base".into());
        data.add("extra-1".into());
        store.save(1000, &data).unwrap();
        let base = vec![vec![0.5f32; FEATURE_DIM], vec![-0.25f32; FEATURE_DIM]];
        store.save_features(1000, "base", &base).unwrap();
        // extra-1은 특징이 없다 (가짜 백엔드로 등록했다): 빠진다
        assert_eq!(store.load_features(1000), vec![("base".to_owned(), base)]);
        let path = dir.join("1000/base.features");
        let mode = fs::metadata(&path).unwrap().permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o600
        );
        assert!(store.save_features(1000, "base", &[vec![1.0; 3]]).is_err());
        store.delete_features(1000, "base").unwrap();
        assert!(store.load_features(1000).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
