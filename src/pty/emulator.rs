use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;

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
            parser: vt100::Parser::new(r, c, 2000),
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
            self.parser.set_size(r, c);
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn set_scrollback(&mut self, offset: usize) {
        self.parser.set_scrollback(offset);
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
        let max_rows = area.height.min(s_rows);
        let max_cols = area.width.min(s_cols);
        let (cur_r, cur_c) = self.screen.cursor_position();
        let show_soft_cursor =
            !self.focused && !self.screen.hide_cursor() && self.screen.scrollback() == 0;

        for row in 0..max_rows {
            for col in 0..max_cols {
                let Some(cell) = self.screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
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

                let text = cell.contents();
                let sym = if text.is_empty() { " " } else { text.as_str() };
                if let Some(dst) = buf.cell_mut((area.x + col, area.y + row)) {
                    dst.set_symbol(sym).set_style(style);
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
