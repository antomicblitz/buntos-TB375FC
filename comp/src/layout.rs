// SPDX-FileCopyrightText: 2026 buntOS contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! 화면 배치: 출력마다 바라는 자리(논리 좌표)를 받아 서로 맞닿고 겹치지 않는 자리로 맞춘다.
//! macOS의 디스플레이 정렬처럼 주 디스플레이는 그대로 두고, 나머지는 이미 놓인 화면의 가장 가까운
//! 가장자리에 붙인다. 화면 사이에 틈이 있으면 포인터와 창이 넘어갈 수 없어서다.

/// 배치할 화면 하나
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    /// 논리 크기 (배율을 나눈 크기)
    pub size: (i32, i32),
    /// 바라는 자리. 없으면 놓인 화면들의 오른쪽 끝 위쪽
    pub desired: Option<(i32, i32)>,
}

/// 맞닿은 변이 이보다 짧으면 붙었다고 보지 않는다 (포인터가 넘어가기 어렵다)
const MIN_SHARED_EDGE: i32 = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// 화면들을 맞춘 자리. `items`의 첫째가 주 디스플레이이고 (0, 0)에 놓는다. 돌려준 자리는 왼쪽 위가
/// (0, 0)이 되게 옮긴다 (주 디스플레이가 왼쪽 위가 아니면 주 디스플레이도 옮겨진다)
pub fn arrange(items: &[Item]) -> Vec<(String, (i32, i32))> {
    let mut placed: Vec<Rect> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let (w, h) = (item.size.0.max(1), item.size.1.max(1));
        let rect = if index == 0 {
            Rect { x: 0, y: 0, w, h }
        } else {
            let right = placed.iter().map(|r| r.x + r.w).max().unwrap_or(0);
            let desired = item.desired.unwrap_or((right, 0));
            snap(&placed, w, h, desired).unwrap_or(Rect {
                x: right,
                y: 0,
                w,
                h,
            })
        };
        placed.push(rect);
    }
    let min_x = placed.iter().map(|r| r.x).min().unwrap_or(0);
    let min_y = placed.iter().map(|r| r.y).min().unwrap_or(0);
    items
        .iter()
        .zip(placed)
        .map(|(item, r)| (item.name.clone(), (r.x - min_x, r.y - min_y)))
        .collect()
}

/// 놓인 화면 하나의 네 변 가운데 바라는 자리에서 가장 가깝고 다른 화면과 겹치지 않는 자리
fn snap(placed: &[Rect], w: i32, h: i32, desired: (i32, i32)) -> Option<Rect> {
    let (dx, dy) = desired;
    let mut best: Option<(i64, Rect)> = None;
    for p in placed {
        // 맞닿은 변이 MIN_SHARED_EDGE 이상이 되게 다른 축의 자리를 묶는다 (화면이 작으면 그만큼만)
        let along = |start: i32, length: i32, wanted: i32, size: i32| {
            let shared = MIN_SHARED_EDGE.min(length).min(size);
            wanted.clamp(start - size + shared, start + length - shared)
        };
        let candidates = [
            Rect {
                x: p.x + p.w,
                y: along(p.y, p.h, dy, h),
                w,
                h,
            },
            Rect {
                x: p.x - w,
                y: along(p.y, p.h, dy, h),
                w,
                h,
            },
            Rect {
                x: along(p.x, p.w, dx, w),
                y: p.y - h,
                w,
                h,
            },
            Rect {
                x: along(p.x, p.w, dx, w),
                y: p.y + p.h,
                w,
                h,
            },
        ];
        for rect in candidates {
            if placed.iter().any(|other| other.overlaps(&rect)) {
                continue;
            }
            let distance = i64::from(rect.x - dx).pow(2) + i64::from(rect.y - dy).pow(2);
            if best.is_none_or(|(d, _)| distance < d) {
                best = Some((distance, rect));
            }
        }
    }
    best.map(|(_, rect)| rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, w: i32, h: i32, desired: Option<(i32, i32)>) -> Item {
        Item {
            name: name.into(),
            size: (w, h),
            desired,
        }
    }

    #[test]
    fn a_new_screen_goes_to_the_right() {
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, None),
        ]);
        assert_eq!(placed[0].1, (0, 0));
        assert_eq!(placed[1].1, (1472, 0));
    }

    #[test]
    fn a_screen_snaps_to_the_nearest_edge() {
        // 왼쪽 아래 조금 떨어진 곳에 놓으면 왼쪽 변에 붙고, 위아래는 바란 대로다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((-2000, 300))),
        ]);
        assert_eq!(placed[1].1, (0, 300));
        assert_eq!(placed[0].1, (1920, 0));
        // 위에 놓으면 위 변에 붙는다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((-200, -1000))),
        ]);
        assert_eq!(placed[1].1, (0, 0));
        assert_eq!(placed[0].1, (200, 1080));
    }

    #[test]
    fn screens_do_not_overlap_or_float() {
        // 주 디스플레이 한가운데에 놓아도 겹치지 않는 가장 가까운 변으로 간다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((100, 100))),
        ]);
        let a = Rect {
            x: placed[0].1.0,
            y: placed[0].1.1,
            w: 1472,
            h: 920,
        };
        let b = Rect {
            x: placed[1].1.0,
            y: placed[1].1.1,
            w: 1920,
            h: 1080,
        };
        assert!(!a.overlaps(&b));
        // 멀리 떨어진 자리도 붙는다: 맞닿은 변이 MIN_SHARED_EDGE 이상이다
        let placed = arrange(&[
            item("DSI-1", 1472, 920, None),
            item("DP-1", 1920, 1080, Some((5000, 5000))),
        ]);
        let b = placed[1].1;
        let a = placed[0].1;
        assert!(b.0 == a.0 + 1472 || b.1 == a.1 + 920);
    }

    #[test]
    fn three_screens() {
        let placed = arrange(&[
            item("A", 1000, 800, None),
            item("B", 1000, 800, None),
            item("C", 1000, 800, Some((500, 900))),
        ]);
        assert_eq!(placed[0].1, (0, 0));
        assert_eq!(placed[1].1, (1000, 0));
        assert_eq!(placed[2].1, (500, 800));
    }
}
