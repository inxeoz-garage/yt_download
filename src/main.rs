mod app;
mod bundled;
mod ytdlp;

use app::App;
use bundled::BundledTools;
use crossterm::event::{self, Event, KeyEventKind};
use std::io;
use std::sync::mpsc;
use std::time::Duration;

fn main() -> io::Result<()> {
    let tools = BundledTools::extract().map_err(io::Error::other)?;
    let (tx, rx) = mpsc::channel();
    let mut app = App::new(tx, tools);
    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, &rx);
    ratatui::restore();
    result
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    rx: &mpsc::Receiver<ytdlp::WorkerEvent>,
) -> io::Result<()> {
    loop {
        terminal.draw(|frame| app.render(frame))?;
        while let Ok(event) = rx.try_recv() {
            app.handle_worker_event(event);
        }
        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && app.handle_key(key)
        {
            break;
        }
    }
    Ok(())
}
