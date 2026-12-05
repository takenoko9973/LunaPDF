pub(crate) const DEFAULT_WHEEL_SCROLL_LINES: u32 = 3;

const WHEEL_PAGESCROLL: u32 = u32::MAX;
const LOGICAL_POINTS_PER_LINE: f32 = 16.0;

pub(crate) fn effective_wheel_lines(lines: u32) -> u32 {
    if lines == 0 || lines == WHEEL_PAGESCROLL {
        DEFAULT_WHEEL_SCROLL_LINES
    } else {
        lines
    }
}

pub(crate) fn calculate_line_scroll_speed(lines: u32, percent: u16) -> f32 {
    LOGICAL_POINTS_PER_LINE * effective_wheel_lines(lines) as f32 * f32::from(percent) / 100.0
}

#[cfg(windows)]
pub(crate) fn line_scroll_speed(percent: u16) -> f32 {
    // winit 0.30.x は Windows の WM_MOUSEWHEEL を 1.0 の LineDelta として渡すだけで、
    // SPI_GETWHEELSCROLLLINES を egui のスクロール量へ反映しない。そのため LunaPDF が
    // SPI の行数から 16 論理ポイント/行を計算し、設定倍率を掛けて、100% を SumatraPDF
    // 相当の通常ホイール距離に補正する。将来 winit/eframe がこの値を反映する更新を
    // 行った場合は二重適用になるため、依存更新時にこの補正を再確認すること。
    let mut lines = 0_u32;
    // SAFETY: SPI_GETWHEELSCROLLLINES が書き込む UINT の出力先に、有効な u32 を渡す。
    let succeeded = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows_sys::Win32::UI::WindowsAndMessaging::SPI_GETWHEELSCROLLLINES,
            0,
            (&mut lines as *mut u32).cast(),
            0,
        )
    };
    let lines = if succeeded == 0 {
        DEFAULT_WHEEL_SCROLL_LINES
    } else {
        effective_wheel_lines(lines)
    };
    calculate_line_scroll_speed(lines, percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_wheel_calculation_uses_sumatra_base_and_safe_line_fallback() {
        assert_eq!(calculate_line_scroll_speed(3, 100), 48.0);
        assert_eq!(calculate_line_scroll_speed(3, 50), 24.0);
        assert_eq!(calculate_line_scroll_speed(5, 100), 80.0);
        assert_eq!(calculate_line_scroll_speed(1, 200), 32.0);
        assert_eq!(calculate_line_scroll_speed(3, 25), 12.0);
        assert_eq!(calculate_line_scroll_speed(3, 300), 144.0);
        assert_eq!(effective_wheel_lines(0), DEFAULT_WHEEL_SCROLL_LINES);
        assert_eq!(effective_wheel_lines(u32::MAX), DEFAULT_WHEEL_SCROLL_LINES);
        assert_eq!(effective_wheel_lines(1), 1);
    }
}
