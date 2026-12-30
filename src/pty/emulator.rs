use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use std::num::NonZeroU16;
use unicode_width::UnicodeWidthStr;

pub struct TerminalEmulator {
    parser: vt100::Parser,
    rows: u16,
    cols: u16,
}

impl TerminalEmulator {
    pub fn new(rows: u16, cols: u16) -> Self {
        let r = rows.max(2);
        let c = cols.max(10);
        Self {
            parser: vt100::Parser::new(
                NonZeroU16::new(r).expect("rows clamped to >= 2"),
                NonZeroU16::new(c).expect("cols clamped to >= 10"),
                2000,
            ),
            rows: r,
            cols: c,
        }
    }

    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let r = rows.max(2);
        let c = cols.max(10);
        if r != self.rows || c != self.cols {
            self.rows = r;
            self.cols = c;
            self.parser.set_size(
                NonZeroU16::new(r).expect("rows clamped to >= 2"),
                NonZeroU16::new(c).expect("cols clamped to >= 10"),
            );
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn set_scrollback(&mut self, offset: usize) {
        self.parser.screen_mut().set_scrollback(offset);
    }

    pub fn scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }
}

pub struct TerminalPaneWidget<'a> {
    screen: &'a vt100::Screen,
    focused: bool,
}

impl<'a> TerminalPaneWidget<'a> {
    pub fn new(screen: &'a vt100::Screen, focused: bool) -> Self {
        Self { screen, focused }
    }
}

impl Widget for TerminalPaneWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let (s_rows, s_cols) = self.screen.size();
        let max_rows = area.height.min(s_rows.get());
        let max_cols = area.width.min(s_cols.get());
        let (cur_r, cur_c) = self.screen.cursor_position();
        let show_soft_cursor =
            !self.focused && !self.screen.hide_cursor() && self.screen.scrollback() == 0;

        for row in 0..max_rows {
            for col in 0..max_cols {
                let Some(cell) = self.screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    if let Some(dst) = buf.cell_mut((area.x + col, area.y + row)) {
                        dst.set_symbol("").set_diff_option(CellDiffOption::Skip);
                    }
                    continue;
                }

                let mut style = Style::default()
                    .fg(map_vt_color(cell.fgcolor()))
                    .bg(map_vt_color(cell.bgcolor()));

                let mut mods = Modifier::empty();
                if cell.bold() {
                    mods |= Modifier::BOLD;
                }
                if cell.italic() {
                    mods |= Modifier::ITALIC;
                }
                if cell.underline() {
                    mods |= Modifier::UNDERLINED;
                }
                if cell.inverse() {
                    mods |= Modifier::REVERSED;
                }
                if show_soft_cursor && row == cur_r && col == cur_c {
                    mods |= Modifier::REVERSED;
                }
                style = style.add_modifier(mods);

                if let Some(dst) = buf.cell_mut((area.x + col, area.y + row)) {
                    if cell.is_wide() && col + 1 >= max_cols {
                        dst.set_symbol(" ")
                            .set_style(style)
                            .set_diff_option(CellDiffOption::None);
                    } else if cell.has_contents() {
                        let text = cell.contents();
                        let sym = if text.is_empty()
                            || (!text.is_ascii()
                                && col + 1 >= max_cols
                                && UnicodeWidthStr::width(text) > 1)
                        {
                            " "
                        } else {
                            text
                        };
                        dst.set_symbol(sym)
                            .set_style(style)
                            .set_diff_option(CellDiffOption::None);
                    } else {
                        dst.set_symbol(" ")
                            .set_style(style)
                            .set_diff_option(CellDiffOption::None);
                    }
                }
            }
        }
    }
}

fn map_vt_color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m1_wide_glyph_sets_skip_on_continuation_and_never_overflows_right_edge() {
        // Screen is 12 cols wide; place '漢' at cols 0..2 and at cols 9..11 (with red bg).
        let mut emu = TerminalEmulator::new(4, 12);
        emu.process("漢2345678\x1b[41m漢\x1b[0m".as_bytes());
        assert!(emu.screen().cell(0, 9).unwrap().is_wide());

        // Render into a 10-col terminal pane right beside a simulated HUD border at col 10.
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 4));
        buf[(10, 0)].set_symbol("│");
        TerminalPaneWidget::new(emu.screen(), true).render(Rect::new(0, 0, 10, 4), &mut buf);

        // In-bounds wide cell at col 0..2 renders '漢' at col 0 and marks col 1 skipped + empty.
        assert_eq!(buf[(0, 0)].symbol(), "漢");
        assert_eq!(buf[(0, 0)].diff_option, CellDiffOption::None);
        assert_eq!(buf[(1, 0)].symbol(), "");
        assert_eq!(buf[(1, 0)].diff_option, CellDiffOption::Skip);

        // Wide cell at col 9 (`col + 1 >= max_cols`) must degrade to " " with cell style
        // so it never overflows into the HUD border at col 10!
        assert_eq!(buf[(9, 0)].symbol(), " ");
        assert_eq!(buf[(9, 0)].diff_option, CellDiffOption::None);
        assert_eq!(buf[(9, 0)].bg, Color::Indexed(1));
        assert_eq!(buf[(10, 0)].symbol(), "│");
        assert_eq!(buf[(10, 0)].diff_option, CellDiffOption::None);
    }

    #[test]
    fn p11_empty_cells_render_space_fast_path_and_clear_stale_skip_flags() {
        let emu = TerminalEmulator::new(2, 10);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        // Simulate a reused buffer cell that previously had `CellDiffOption::Skip`
        buf[(3, 0)].set_symbol("").set_diff_option(CellDiffOption::Skip);

        TerminalPaneWidget::new(emu.screen(), true).render(Rect::new(0, 0, 10, 2), &mut buf);

        assert_eq!(buf[(3, 0)].symbol(), " ");
        assert_eq!(buf[(3, 0)].diff_option, CellDiffOption::None);
    }
}
