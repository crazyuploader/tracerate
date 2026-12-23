//! Redraws the report in place on stderr while the tests run.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use console::Term;

use crate::output::View;

const FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// Terminals without synchronized output ignore these; the rest show each
/// frame whole instead of mid-redraw.
const SYNC_START: &str = "\x1b[?2026h";
const SYNC_END: &str = "\x1b[?2026l";

pub struct Live {
    view: Mutex<View>,
    painter: Mutex<Painter>,
}

struct Painter {
    term: Term,
    /// Width of each line on screen, so a redraw knows how far to move up.
    drawn: Vec<usize>,
    tick: usize,
    active: bool,
}

/// A panic elsewhere must not leave the display frozen, so poisoning is ignored.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Screen rows taken by lines of these widths. A terminal made narrower since
/// the last frame has rewrapped them.
fn rows_on_screen(widths: &[usize], cols: usize) -> usize {
    widths
        .iter()
        .map(|w| w.div_ceil(cols.max(1)).max(1))
        .sum::<usize>()
}

impl Live {
    /// Starts drawing `view`. With `enabled` false nothing is ever drawn and
    /// this only holds the view.
    pub fn start(view: View, enabled: bool) -> Arc<Self> {
        let live = Arc::new(Self {
            view: Mutex::new(view),
            painter: Mutex::new(Painter {
                term: Term::buffered_stderr(),
                drawn: Vec::new(),
                tick: 0,
                active: enabled,
            }),
        });
        if enabled {
            let _ = lock(&live.painter).term.hide_cursor();
            let live = live.clone();
            tokio::spawn(async move {
                while live.draw() {
                    tokio::time::sleep(FRAME_INTERVAL).await;
                }
            });
        }
        live
    }

    /// Changes the view; the next frame shows it.
    pub fn update(&self, change: impl FnOnce(&mut View)) {
        change(&mut lock(&self.view));
    }

    /// Draws one frame. Returns false once drawing has ended.
    fn draw(&self) -> bool {
        let mut painter = lock(&self.painter);
        if painter.active {
            painter.tick += 1;
            let tick = painter.tick;
            // Nothing useful to do if stderr is gone.
            let _ = painter.paint(&lock(&self.view), Some(tick), true);
        }
        painter.active
    }

    /// Stops drawing, erases the live frame and hands over the view for the
    /// final report.
    pub fn finish(&self) -> View {
        let mut painter = lock(&self.painter);
        if painter.active {
            painter.active = false;
            let _ = painter.erase();
            let _ = painter.term.show_cursor();
            let _ = painter.term.flush();
        }
        std::mem::take(&mut *lock(&self.view))
    }

    /// Stops drawing but leaves what was measured so far on screen.
    pub fn cancel(&self) {
        let mut painter = lock(&self.painter);
        if painter.active {
            painter.active = false;
            let mut view = lock(&self.view);
            view.status = "Cancelled";
            let _ = painter.paint(&view, None, false);
            let _ = painter.term.show_cursor();
            let _ = painter.term.flush();
        }
    }
}

impl Painter {
    /// With `fit`, cuts the frame to the screen. A taller one scrolls and could
    /// not be erased, which only matters if another frame follows.
    fn paint(&mut self, view: &View, tick: Option<usize>, fit: bool) -> std::io::Result<()> {
        let (rows, cols) = self.term.size();
        let color = console::colors_enabled_stderr();
        let mut lines = view.frame(color, cols as usize, tick);
        if fit {
            lines.truncate((rows as usize).saturating_sub(1));
        }

        if color {
            self.term.write_str(SYNC_START)?;
        }
        // Line by line: clearing from the top row down makes tmux save the
        // screen to its scrollback, once for every frame.
        self.move_to_top()?;
        for line in &lines {
            // One column short: some terminals wrap on the last one.
            let line = console::truncate_str(line, (cols as usize).saturating_sub(1), "…");
            self.drawn.push(console::measure_text_width(&line));
            self.term.clear_line()?;
            self.term.write_line(&line)?;
        }
        // Whatever a taller frame before this one left behind.
        self.term.clear_to_end_of_screen()?;
        if color {
            self.term.write_str(SYNC_END)?;
        }
        self.term.flush()
    }

    /// Moves to the first row of the last frame, and returns the rows it took.
    fn move_to_top(&mut self) -> std::io::Result<usize> {
        let rows = rows_on_screen(&self.drawn, self.term.size().1 as usize);
        self.drawn.clear();
        if rows > 0 {
            self.term.move_cursor_up(rows)?;
        }
        Ok(rows)
    }

    fn erase(&mut self) -> std::io::Result<()> {
        let rows = self.move_to_top()?;
        for _ in 0..rows {
            self.term.clear_line()?;
            self.term.move_cursor_down(1)?;
        }
        if rows > 0 {
            self.term.move_cursor_up(rows)?;
        }
        Ok(())
    }
}

/// Gives the cursor back if a panic unwinds past the normal ending.
impl Drop for Painter {
    fn drop(&mut self) {
        if self.active {
            let _ = self.term.show_cursor();
            let _ = self.term.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_count_empty_and_rewrapped_lines() {
        assert_eq!(rows_on_screen(&[0, 10, 79], 80), 3);
        // Narrowed to 40 columns: the 79-wide line now takes two rows.
        assert_eq!(rows_on_screen(&[0, 10, 79], 40), 4);
        assert_eq!(rows_on_screen(&[], 80), 0);
    }

    #[test]
    fn disabled_live_still_holds_the_view() {
        let live = Live::start(View::default(), false);
        live.update(|v| v.status = "Testing download");
        assert!(!live.draw());
        assert_eq!(live.finish().status, "Testing download");
    }
}
