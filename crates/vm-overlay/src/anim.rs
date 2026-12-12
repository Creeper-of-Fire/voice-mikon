// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/anim.rs。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。

use std::time::Instant;

/// 单位区间的三次 ease-out，沿用原生窗口的浮点运算顺序。
pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// 单位区间的三次缓入缓出（ease-in-out），适合悬浮窗形态变换与挂起/展开过渡。
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

/// 轻微回弹的 ease-out，适合桌面卡片/气泡弹入。
pub fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 1.15;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

/// 指数平滑逼近（与帧率无关），返回（新值，是否仍在过渡中）。
pub fn approach(current: f32, target: f32, dt: f32, speed: f32, epsilon: f32) -> (f32, bool) {
    let diff = target - current;
    if diff.abs() <= epsilon {
        return (target, false);
    }
    let alpha = 1.0 - (-speed * dt.clamp(0.0, 0.1)).exp();
    let next = current + diff * alpha;
    if (target - next).abs() <= epsilon {
        (target, false)
    } else {
        (next, true)
    }
}

/// 窗口出现/消失的淡入淡出时长。
///
/// voice-mikon 的取值来自 capsule.css：`.textbar` 与 `.recording-pill` 都是
/// `transition: opacity .2s ease` —— 入场与退场同一条曲线、同一时长。
pub const TRANSITION_ENTER_MS: u64 = 200;
pub const TRANSITION_EXIT_MS: u64 = 200;

/// CSS `cubic-bezier(x1, y1, x2, y2)` 求值：x 为时间进度（0..1），返回缓动后的进度。
///
/// 覆盖层里的每一段形变/淡入淡出都直接抄的 capsule.css 的 `cubic-bezier(...)`，
/// 所以曲线必须按 CSS 的定义求值，而不是换成"差不多"的 ease-out。
/// 牛顿迭代求解 x(t)=x，斜率退化时退回二分 —— 与浏览器实现同一种做法。
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let sample = |t: f32| ((ax * t + bx) * t + cx) * t;
    let slope = |t: f32| (3.0 * ax * t + 2.0 * bx) * t + cx;
    let mut t = x;
    for _ in 0..8 {
        let dx = sample(t) - x;
        if dx.abs() < 1e-6 {
            return ((ay * t + by) * t + cy) * t;
        }
        let d = slope(t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= dx / d;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    t = x;
    for _ in 0..32 {
        let value = sample(t);
        if (value - x).abs() < 1e-6 {
            break;
        }
        if value < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    ((ay * t + by) * t + cy) * t
}

/// CSS 关键字 `ease` = `cubic-bezier(.25, .1, .25, 1)`（capsule.css 的 `ease` 过渡）。
pub fn ease(x: f32) -> f32 {
    cubic_bezier(0.25, 0.1, 0.25, 1.0, x)
}

/// 窗口出现/消失的过渡动画驱动器：只输出 0..1 的视觉进度，
/// 透明度与位移怎么用它由各自窗口决定。只认 Show/Hide 语义——
/// 状态内容更新（如录音中改文案）不重播动画。
pub struct Transition {
    /// 未缓动的线性进度：0 完全隐藏，1 完全显示。
    progress: f32,
    /// +1 入场中，-1 退场中，0 静止。
    direction: i8,
    last_tick: Option<Instant>,
}

impl Transition {
    pub fn new(shown: bool) -> Self {
        Self {
            progress: if shown { 1.0 } else { 0.0 },
            direction: 0,
            last_tick: None,
        }
    }

    /// 进入或回到显示态。已完全显示时是空操作；退场中途调用则从当前位置反向回播。
    pub fn show(&mut self) {
        if self.progress >= 1.0 {
            // Hide 后首帧尚未推进就收到 Show：必须撤销退场方向，
            // 否则随后定时器仍会把刚重新打开的窗口隐藏。
            self.direction = 0;
            self.last_tick = None;
        } else if self.direction != 1 {
            self.direction = 1;
            self.last_tick = None;
        }
    }

    /// 开始退场；返回当前是否有可见内容可退（没有则调用方应立即隐藏，不必等动画）。
    pub fn hide(&mut self) -> bool {
        if self.progress > 0.0 {
            self.direction = -1;
            self.last_tick = None;
            true
        } else {
            false
        }
    }

    pub fn is_animating(&self) -> bool {
        self.direction != 0
    }

    pub fn is_fully_hidden(&self) -> bool {
        self.progress <= 0.0 && self.direction <= 0
    }

    /// 推进一帧，返回（缓动后的视觉进度，本次是否刚好到达终点）。
    pub fn tick(&mut self, now: Instant) -> (f32, bool) {
        let dt = self
            .last_tick
            .replace(now)
            .map(|last| now.saturating_duration_since(last).as_secs_f32())
            .unwrap_or(0.0);
        self.advance(dt)
    }

    /// 与 tick 分离的纯推进逻辑，便于单测注入固定帧间隔。
    pub fn advance(&mut self, dt_seconds: f32) -> (f32, bool) {
        let mut just_finished = false;
        if self.direction != 0 {
            let duration_ms = if self.direction > 0 {
                TRANSITION_ENTER_MS
            } else {
                TRANSITION_EXIT_MS
            } as f32;
            self.progress += dt_seconds * 1000.0 / duration_ms * self.direction as f32;
            if self.direction > 0 && self.progress >= 1.0 {
                self.progress = 1.0;
                self.direction = 0;
                just_finished = true;
            } else if self.direction < 0 && self.progress <= 0.0 {
                self.progress = 0.0;
                self.direction = 0;
                just_finished = true;
            }
        }
        (self.visual(), just_finished)
    }

    /// 缓动后的视觉进度。入场与退场都是 CSS 的 `ease`（capsule.css 的
    /// `transition: opacity .2s ease` 双向同一条曲线）。
    pub fn visual(&self) -> f32 {
        ease(self.progress.clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_cancels_exit_before_its_first_frame() {
        let mut transition = Transition::new(true);
        assert!(transition.hide());
        transition.show();
        transition.advance(1.0);
        assert_eq!(transition.visual(), 1.0);
        assert!(!transition.is_animating());
        assert!(!transition.is_fully_hidden());
    }

    #[test]
    fn enter_animates_from_zero_and_finishes() {
        let mut t = Transition::new(false);
        t.show();
        assert!(t.is_animating());
        assert_eq!(t.visual(), 0.0);
        let mut finished = false;
        while !finished {
            finished = t.advance(0.016).1;
        }
        assert_eq!(t.visual(), 1.0);
        assert!(!t.is_animating());
    }

    #[test]
    fn exit_animates_and_reports_completion() {
        let mut t = Transition::new(true);
        assert!(t.hide());
        assert!(t.is_animating());
        let mut finished = false;
        while !finished {
            finished = t.advance(0.016).1;
        }
        assert!(t.is_fully_hidden());
        assert_eq!(t.visual(), 0.0);
    }

    #[test]
    fn hide_on_fully_hidden_is_a_noop_signal() {
        let mut t = Transition::new(false);
        assert!(!t.hide(), "已完全隐藏时不应再走动画");
    }

    #[test]
    fn show_during_exit_reverses_from_current_progress() {
        let mut t = Transition::new(true);
        t.hide();
        // 退场播到约一半。
        t.advance(0.07);
        let mid = t.visual();
        assert!(mid > 0.0 && mid < 1.0);
        t.show();
        assert!(t.is_animating());
        // 反转后继续向上走而不是跳变。
        let (next, _) = t.advance(0.016);
        assert!(next > 0.0 && next <= 1.0);
    }

    #[test]
    fn state_change_while_shown_does_not_replay() {
        let mut t = Transition::new(true);
        t.show();
        assert!(!t.is_animating(), "完全显示时 show 是空操作");
    }

    #[test]
    fn cubic_bezier_matches_css_control_points() {
        // 端点恒等，中点对称曲线（.25,.85,.3,1 是球→胶囊的形变曲线）过半时已走完大半。
        assert_eq!(cubic_bezier(0.25, 0.85, 0.3, 1.0, 0.0), 0.0);
        assert_eq!(cubic_bezier(0.25, 0.85, 0.3, 1.0, 1.0), 1.0);
        let mid = cubic_bezier(0.25, 0.85, 0.3, 1.0, 0.5);
        assert!(mid > 0.75 && mid < 0.95, "形变曲线是先快后慢：{mid}");
        // 线性控制点退化为恒等。
        for x in [0.0, 0.1, 0.5, 0.9, 1.0] {
            assert!((cubic_bezier(0.0, 0.0, 1.0, 1.0, x) - x).abs() < 1e-4);
        }
        // ease 曲线单调。
        let mut previous = 0.0;
        for step in 1..=20 {
            let value = ease(step as f32 / 20.0);
            assert!(value >= previous, "ease 必须单调：{previous} -> {value}");
            previous = value;
        }
    }

    #[test]
    fn enter_duration_is_respected() {
        let mut t = Transition::new(false);
        t.show();
        // 恰好播完整个入场时长后应到达终点。
        let _ = t.advance(TRANSITION_ENTER_MS as f32 / 1000.0);
        assert_eq!(t.visual(), 1.0);
    }
}
