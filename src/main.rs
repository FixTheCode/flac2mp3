// Windows would otherwise open a terminal window beside the app
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// makes MP3 files of FLAC files, each in the folder of its FLAC.
///
/// files and folders are dropped on the window or picked. Convert makes the MP3s at the chosen
/// bitrate, and copies the tags and the album art.
mod awake;
mod batch;
mod convert;
mod folders;
mod tags;

use batch::{FileEvent, Stopper};
use convert::{BEST_BITRATE, BITRATES};
use folders::Found;

use eframe::{egui, icon_data};

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread::JoinHandle;

const APP_NAME: &str = "FLAC to MP3";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_ID: &str = "flac-to-mp3";

const START_MESSAGE: &str = "Drop FLAC files or folders here, or press Add files";

const BORDER_WIDTH_LARGE: f32 = 5.0;
const BORDER_WIDTH_NORMAL: f32 = 1.0;

// change this to make all of the text larger or smaller. the rest of the window scales with it
const DEFAULT_FONT_SIZE: f32 = 12.5;

// sizes below were chosen for 12.5 point text
const FONT_SCALE: f32 = DEFAULT_FONT_SIZE / 12.5;

const ROW_HEIGHT: f32 = 20.0 * FONT_SCALE;
const ROW_SPACING: f32 = 6.0;
const COLUMN_SPACING: f32 = 12.0;
const STATUS_WIDTH: f32 = 110.0 * FONT_SCALE;

const WINDOW_SIZE: egui::Vec2 = egui::vec2(800.0 * FONT_SCALE, 560.0 * FONT_SCALE);
const MIN_WINDOW_SIZE: egui::Vec2 = egui::vec2(620.0 * FONT_SCALE, 360.0 * FONT_SCALE);

// space between the window edge and its content
const CONTENT_PADDING: i8 = 16;

// space around the text in every button
const BUTTON_PADDING: egui::Vec2 = egui::vec2(16.0, 8.0);

// the buttons at the top are the same size
const TOP_BUTTON_SIZE: egui::Vec2 = egui::vec2(110.0 * FONT_SCALE, 30.0 * FONT_SCALE);
const TOP_BUTTON_SPACING: f32 = 8.0;

// the window is always dark, whichever colours macOS or Windows is set to. these are the colours of
// the BPM Analyser
const BACKGROUND_COLOUR: egui::Color32 = egui::Color32::from_gray(30);
const DROP_BACKGROUND_COLOUR: egui::Color32 = egui::Color32::from_rgb(40, 60, 100);
const SELECTED_COLOUR: egui::Color32 = egui::Color32::from_rgb(0, 92, 128);
const TEXT_COLOUR: egui::Color32 = egui::Color32::from_gray(225);
const STRONG_TEXT_COLOUR: egui::Color32 = egui::Color32::WHITE;
const ERROR_COLOUR: egui::Color32 = egui::Color32::LIGHT_RED;
const DONE_COLOUR: egui::Color32 = egui::Color32::LIGHT_GREEN;
const NOTE_COLOUR: egui::Color32 = egui::Color32::from_rgb(0, 212, 255);

// results of the background threads
enum Event {
    // empty if the picker was closed without choosing anything
    Picked(Vec<PathBuf>),
    Found(Found),
    File(usize, FileEvent),
    Ended,
}

// only one of these runs at a time
enum Task {
    Searching,
    Converting { stopper: Stopper, thread: JoinHandle<()> },
}

// something that would lose work, so the user is asked first
#[derive(Clone, Debug, PartialEq)]
enum Question {
    // this many MP3s are already there
    Replace(usize),
    Close,
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Waiting,
    Converting(f32),
    Done,
    // the MP3 was already there, and the user chose to keep it
    Skipped,
    Failed(String),
}

struct Row {
    flac: PathBuf,
    status: Status,
}

struct MyApp {
    message: String,
    message_is_error: bool,

    sender: mpsc::Sender<Event>,
    receiver: mpsc::Receiver<Event>,

    picking: bool,
    task: Option<Task>,

    // always starts at the best one, so an earlier choice can't lower the quality unnoticed
    kbps: u32,
    rows: Vec<Row>,

    question: Option<Question>,
    // the user agreed to close
    closing: bool,
}

fn main() -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE)
            .with_icon(load_icon())
            .with_app_id(APP_ID),
        ..Default::default()
    };

    eframe::run_native(
        &format!("{APP_NAME} v{APP_VERSION}"),
        options,
        Box::new(|cc| {
            apply_style(&cc.egui_ctx);

            // files that were dropped on the icon, or given in a terminal
            let mut app = MyApp::default();
            let paths: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
            if !paths.is_empty() {
                app.search(&cc.egui_ctx, paths);
            }
            Ok(Box::new(app))
        }),
    )
}

// set the colours, text size and button padding for the whole window
fn apply_style(ctx: &egui::Context) {
    // By default egui follows the system, which puts dark text on our dark background in light mode
    ctx.set_theme(egui::Theme::Dark);

    ctx.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size *= FONT_SCALE;
        }

        style.spacing.button_padding = BUTTON_PADDING;
        // Keep the scroll bars visible instead of only showing them on hover
        style.spacing.scroll = egui::style::ScrollStyle::solid();

        let visuals = &mut style.visuals;

        visuals.panel_fill = BACKGROUND_COLOUR;
        visuals.selection.bg_fill = SELECTED_COLOUR;
        visuals.selection.stroke.color = STRONG_TEXT_COLOUR;

        // Labels and headings, then buttons
        visuals.widgets.noninteractive.fg_stroke.color = TEXT_COLOUR;
        visuals.widgets.inactive.fg_stroke.color = TEXT_COLOUR;
        visuals.widgets.active.fg_stroke.color = STRONG_TEXT_COLOUR;
    });
}

// the png is embedded in the executable at compile time. there is no runtime dependency
fn load_icon() -> egui::IconData {
    // a Mac app made by build-mac.sh has its own icon, which macOS rounds to match the others. an
    // icon set here would replace it. empty data leaves it alone
    let in_mac_app = cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|path| {
            path.parent().is_some_and(|folder| folder.ends_with("Contents/MacOS"))
        });
    if in_mac_app {
        return egui::IconData::default();
    }

    icon_data::from_png_bytes(include_bytes!("../assets/flac-to-mp3.png"))
        .expect("Failed to load application icon")
}

fn count(number: usize, thing: &str) -> String {
    format!("{number} {thing}{}", if number == 1 { "" } else { "s" })
}

impl Default for MyApp {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();

        Self {
            message: START_MESSAGE.to_string(),
            message_is_error: false,
            sender,
            receiver,
            picking: false,
            task: None,
            kbps: BEST_BITRATE,
            rows: Vec::new(),
            question: None,
            closing: false,
        }
    }
}

impl MyApp {
    fn say(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_is_error = false;
    }

    fn say_error(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.message_is_error = true;
    }

    fn is_converting(&self) -> bool {
        matches!(self.task, Some(Task::Converting { .. }))
    }

    // runs work in the background
    fn start(
        &self,
        ctx: &egui::Context,
        work: impl FnOnce(&(dyn Fn(Event) + Sync)) + Send + 'static,
    ) -> JoinHandle<()> {
        let sender = self.sender.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            work(&|event| {
                let _ = sender.send(event);
                ctx.request_repaint();
            });
        })
    }

    // ------------------------------------------
    // Add files
    // ------------------------------------------

    // macOS needs a dialog to be created on the main thread, so only the waiting is done in the
    // background
    fn pick(&mut self, ctx: &egui::Context, window: &eframe::Frame, folders: bool) {
        let dialog = rfd::AsyncFileDialog::new().set_parent(window);
        let picked: std::pin::Pin<Box<dyn Future<Output = _> + Send>> = if folders {
            Box::pin(dialog.set_title("Choose folders with FLAC files").pick_folders())
        } else {
            let dialog = dialog.set_title("Choose FLAC files");
            Box::pin(dialog.add_filter("FLAC", &["flac", "FLAC"]).pick_files())
        };

        self.picking = true;
        self.start(ctx, move |send| {
            let files = pollster::block_on(picked).unwrap_or_default();
            send(Event::Picked(files.iter().map(|file| file.path().to_path_buf()).collect()));
        });
    }

    // a folder can hold many others, so this is done in the background
    fn search(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.task.is_some() {
            self.say_error("Wait until this is finished before you add more");
            return;
        }
        self.start(ctx, move |send| send(Event::Found(folders::find(paths))));
        self.task = Some(Task::Searching);
    }

    fn receive_found(&mut self, found: Found) {
        let mut known: HashSet<PathBuf> = self.rows.iter().map(|row| row.flac.clone()).collect();
        let nothing = found.flacs.is_empty();
        for flac in found.flacs {
            if known.insert(flac.clone()) {
                self.rows.push(Row { flac, status: Status::Waiting });
            }
        }

        let mut notes = String::new();
        if found.ignored > 0 {
            notes += &format!(". Ignored {} that aren't FLAC", count(found.ignored, "file"));
        }
        if found.unreadable > 0 {
            notes += &format!(". Could not open {}", count(found.unreadable, "folder"));
        }
        if nothing {
            self.say_error(format!("Found no FLAC files{notes}"));
        } else {
            self.say(format!("{} in the list. Press Convert{notes}", count(self.rows.len(), "file")));
        }
    }

    // ------------------------------------------
    // Convert
    // ------------------------------------------

    fn request_convert(&mut self, ctx: &egui::Context) {
        let existing = self.rows.iter().filter(|row| convert::mp3_path(&row.flac).exists()).count();
        if existing > 0 {
            self.question = Some(Question::Replace(existing));
        } else {
            self.convert(ctx, false);
        }
    }

    // without `replace`, files that already have an MP3 are skipped
    fn convert(&mut self, ctx: &egui::Context, replace: bool) {
        let mut targets = HashSet::new();
        let mut files = Vec::new();
        for (index, row) in self.rows.iter_mut().enumerate() {
            let target = convert::mp3_path(&row.flac);
            row.status = if !replace && target.exists() {
                Status::Skipped
            } else if targets.insert(target) {
                files.push((index, row.flac.clone()));
                Status::Waiting
            } else {
                // such as a.flac and a.FLAC on Linux
                Status::Failed("another file in the list makes the same MP3".to_string())
            };
        }

        let job = batch::Job { files, kbps: self.kbps, replace };
        let stopper = Stopper::default();
        let thread_stopper = stopper.clone();
        let thread = self.start(ctx, move |send| {
            batch::run(&job, &thread_stopper, |row, event| send(Event::File(row, event)));
            send(Event::Ended);
        });
        self.say(format!("Converting to {} kbps MP3", self.kbps));
        self.task = Some(Task::Converting { stopper, thread });
    }

    fn receive_file(&mut self, index: usize, event: FileEvent) {
        self.rows[index].status = match event {
            FileEvent::Progress(part) => Status::Converting(part),
            FileEvent::Done => Status::Done,
            FileEvent::Failed(reason) => Status::Failed(reason),
            FileEvent::Stopped => Status::Waiting,
        };
    }

    fn receive_end(&mut self, stopped: bool) {
        let number = |wanted: fn(&Status) -> bool| {
            self.rows.iter().filter(|row| wanted(&row.status)).count()
        };
        let done = number(|status| *status == Status::Done);
        let skipped = number(|status| *status == Status::Skipped);
        let failed = number(|status| matches!(status, Status::Failed(_)));
        let waiting = number(|status| *status == Status::Waiting);

        let mut message = format!("made {} at {} kbps", count(done, "MP3"), self.kbps);
        if skipped > 0 {
            message += &format!(", skipped {skipped}");
        }

        let stopped = stopped && waiting > 0;
        if failed > 0 {
            let start = if stopped { "Stopped: " } else { "" };
            self.say_error(format!(
                "{start}{} failed, {message}. Point at Failed to see why",
                count(failed, "file")
            ));
        } else if stopped {
            self.say(format!("Stopped: {message}"));
        } else {
            self.say(format!("Finished: {message}, beside the FLAC files"));
        }
    }

    // ------------------------------------------
    // Background results
    // ------------------------------------------

    fn receive_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.receiver.try_recv() {
            match event {
                Event::Picked(paths) => {
                    self.picking = false;
                    if !paths.is_empty() {
                        self.search(ctx, paths);
                    }
                }
                Event::Found(found) => {
                    self.task = None;
                    self.receive_found(found);
                }
                Event::File(index, event) => self.receive_file(index, event),
                Event::Ended => {
                    let task = self.task.take();
                    let stopped = matches!(task, Some(Task::Converting { stopper, .. })
                        if stopper.load(Ordering::Relaxed));
                    self.receive_end(stopped);
                    // it no longer matters if the conversion ended by itself
                    if self.question == Some(Question::Close) {
                        self.question = None;
                    }
                }
            }
        }
    }

    // ------------------------------------------
    // Questions
    // ------------------------------------------

    fn show_question(&mut self, ctx: &egui::Context) {
        let Some(question) = self.question.clone() else {
            return;
        };

        let (title, detail, buttons): (_, _, &[&str]) = match &question {
            Question::Replace(files) => (
                format!("Replace {}?", count(*files, "MP3")),
                "These are already beside their FLAC files. Replacing can't be undone.",
                &["Cancel", "Skip them", "Replace"],
            ),
            Question::Close => (
                "Stop converting and close?".to_string(),
                "The MP3s that are finished are kept.",
                &["Keep converting", "Stop and close"],
            ),
        };

        let mut answer = None;

        let modal = egui::Modal::new(egui::Id::new("question")).show(ctx, |ui| {
            ui.heading(title);
            ui.add_space(5.0);
            ui.label(detail);
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                for (index, text) in buttons.iter().enumerate() {
                    if ui.button(*text).clicked() {
                        answer = Some(index);
                    }
                }
            });
        });

        // Esc, or a click outside the question. the first button never loses anything
        if answer.is_none() && modal.should_close() {
            answer = Some(0);
        }
        let Some(answer) = answer else {
            return;
        };

        self.question = None;
        match (question, answer) {
            (_, 0) => {}
            (Question::Replace(_), answer) => self.convert(ctx, answer == 2),
            (Question::Close, _) => {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    // ------------------------------------------
    // Window
    // ------------------------------------------

    fn show_buttons(&mut self, ui: &mut egui::Ui, window: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let idle = self.task.is_none() && !self.picking;
        let loaded = !self.rows.is_empty();

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = TOP_BUTTON_SPACING;

            let mut button = |text: &str, enabled: bool| {
                ui.add_enabled_ui(enabled, |ui| {
                    ui.add_sized(TOP_BUTTON_SIZE, egui::Button::new(text))
                })
                .inner
            };

            let files = button("Add files", idle);
            let folder =
                button("Add folder", idle).on_hover_text("Also adds the folders inside it");
            // The button that started the conversion stops it
            let convert = if self.is_converting() {
                button("Stop", true)
            } else {
                button("Convert", idle && loaded)
                    .on_hover_text("Make an MP3 beside each FLAC file. The FLAC files are kept")
            };
            let clear = button("Clear", idle && loaded)
                .on_hover_text("Empty this list. No files are deleted");

            if files.clicked() {
                self.pick(&ctx, window, false);
            }
            if folder.clicked() {
                self.pick(&ctx, window, true);
            }
            if convert.clicked() {
                if let Some(Task::Converting { stopper, .. }) = &self.task {
                    stopper.store(true, Ordering::Relaxed);
                } else {
                    self.request_convert(&ctx);
                }
            }
            if clear.clicked() {
                self.rows.clear();
                self.say(START_MESSAGE);
            }

            let status = match &self.task {
                None => return,
                Some(Task::Searching) => "Looking for FLAC files".to_string(),
                Some(Task::Converting { stopper, .. }) if stopper.load(Ordering::Relaxed) => {
                    "Stopping".to_string()
                }
                Some(Task::Converting { .. }) => {
                    let busy = |row: &&Row| {
                        matches!(row.status, Status::Waiting | Status::Converting(_))
                    };
                    let left = self.rows.iter().filter(busy).count();
                    format!("{left} left")
                }
            };
            ui.add_space(TOP_BUTTON_SPACING);
            ui.spinner();
            ui.add(egui::Label::new(status).truncate());
        });
    }

    fn show_bitrates(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(!self.is_converting(), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().button_padding.y = 4.0;
                // Without this, the first label sits higher than the rest
                ui.set_min_height(ROW_HEIGHT + 4.0);

                ui.label("Bitrate");
                for kbps in BITRATES {
                    let hint = if kbps == BEST_BITRATE {
                        "The best quality that an MP3 can have".to_string()
                    } else {
                        let smaller = 100 - 100 * kbps / BEST_BITRATE;
                        format!("Files are {smaller}% smaller than at {BEST_BITRATE}")
                    };
                    ui.selectable_value(&mut self.kbps, kbps, kbps.to_string()).on_hover_text(hint);
                }
                ui.label("kbps");
            });
        });
    }

    fn show_files(&self, ui: &mut egui::Ui) {
        let scroll_bar = ui.spacing().scroll.allocated_width();
        let rest = ui.available_width() - STATUS_WIDTH - 2.0 * COLUMN_SPACING - scroll_bar;
        let name_width = (rest * 0.55).max(100.0);
        let folder_width = (rest - name_width).max(80.0);

        ui.spacing_mut().item_spacing = egui::vec2(COLUMN_SPACING, ROW_SPACING);

        ui.horizontal(|ui| {
            for (width, name) in
                [(name_width, "File"), (folder_width, "Folder"), (STATUS_WIDTH, "Status")]
            {
                cell(ui, width, |ui| ui.strong(name));
            }
        });

        // Only the rows in view are drawn, because a music folder can hold thousands
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(
            ui,
            ROW_HEIGHT,
            self.rows.len(),
            |ui, range| {
                for row in &self.rows[range] {
                    ui.horizontal(|ui| {
                        let name = row.flac.file_name().unwrap_or_default().to_string_lossy();
                        let folder = row.flac.parent().unwrap_or(Path::new("")).display();
                        cell(ui, name_width, |ui| ui.add(egui::Label::new(name).truncate()));
                        cell(ui, folder_width, |ui| {
                            ui.add(egui::Label::new(folder.to_string()).truncate())
                        });
                        cell(ui, STATUS_WIDTH, |ui| match &row.status {
                            Status::Waiting => ui.label(""),
                            Status::Converting(part) => {
                                ui.add(egui::ProgressBar::new(*part).show_percentage())
                            }
                            Status::Done => ui.colored_label(DONE_COLOUR, "Done"),
                            Status::Skipped => {
                                ui.label("Skipped").on_hover_text("Its MP3 was already there")
                            }
                            Status::Failed(reason) => {
                                ui.colored_label(ERROR_COLOUR, "Failed").on_hover_text(reason)
                            }
                        });
                    });
                }
            },
        );
    }
}

// a part of a row with a fixed width, so that the columns line up
fn cell<R>(ui: &mut egui::Ui, width: f32, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(width, ROW_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            content(ui)
        },
    )
    .inner
}

impl eframe::App for MyApp {
    // don't leave half a file behind
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(Task::Converting { stopper, thread }) = self.task.take() {
            stopper.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    }

    fn update(&mut self, ctx: &egui::Context, window: &mut eframe::Frame) {
        self.receive_events(ctx);

        if ctx.input(|i| i.viewport().close_requested()) && !self.closing && self.is_converting() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.question = Some(Question::Close);
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        let dropped: Vec<_> = dropped.into_iter().filter_map(|file| file.path).collect();
        if !dropped.is_empty() && self.question.is_none() {
            self.search(ctx, dropped);
        }

        self.show_question(ctx);

        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let (fill, border_width, border_colour) = if hovering {
            (DROP_BACKGROUND_COLOUR, BORDER_WIDTH_LARGE, egui::Color32::LIGHT_BLUE)
        } else {
            (BACKGROUND_COLOUR, BORDER_WIDTH_NORMAL, egui::Color32::DARK_GRAY)
        };
        let frame = egui::Frame::new()
            .fill(fill)
            .stroke(egui::Stroke::new(border_width, border_colour))
            // The content must not move when the border gets thicker
            .inner_margin(f32::from(CONTENT_PADDING) - border_width);

        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                if hovering {
                    ui.label("Release to add the FLAC files");
                } else if self.message_is_error {
                    ui.colored_label(ERROR_COLOUR, &self.message);
                } else {
                    ui.label(&self.message);
                }
            });

            ui.add_space(12.0);
            self.show_buttons(ui, window);
            ui.add_space(8.0);
            self.show_bitrates(ui);
            ui.add_space(12.0);

            if !self.rows.is_empty() {
                self.show_files(ui);
                return;
            }

            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("♫").size(80.0).color(NOTE_COLOUR));
                ui.add_space(15.0);
                ui.heading("Drop FLAC Files or Folders Here");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tests::TestFolder;
    use std::time::{Duration, Instant};

    fn wait(app: &mut MyApp, ctx: &egui::Context) {
        let started = Instant::now();
        while app.task.is_some() {
            assert!(started.elapsed() < Duration::from_secs(60), "{}", app.message);
            std::thread::sleep(Duration::from_millis(5));
            app.receive_events(ctx);
        }
    }

    fn open(folder: &TestFolder, ctx: &egui::Context) -> MyApp {
        let mut app = MyApp::default();
        app.search(ctx, vec![folder.0.clone()]);
        wait(&mut app, ctx);
        app
    }

    #[test]
    fn a_folder_becomes_320_kbps_mp3s_and_one_bad_file_does_not_stop_the_rest() {
        let folder = TestFolder::new("app-folder");
        let ctx = egui::Context::default();
        for number in 0..12 {
            folder.tone(&format!("{number:02}.flac"), 1.0, &[]);
        }
        folder.add("05.flac", b"broken");
        let mut app = open(&folder, &ctx);
        assert_eq!((app.rows.len(), app.kbps), (12, 320));

        app.request_convert(&ctx);
        wait(&mut app, &ctx);
        assert!(app.message.starts_with("1 file failed, made 11 MP3s at 320 kbps"), "{}", app.message);
        for (index, row) in app.rows.iter().enumerate() {
            assert_eq!(matches!(row.status, Status::Failed(_)), index == 5);
            assert_eq!(convert::mp3_path(&row.flac).exists(), index != 5);
        }
        assert_eq!(folder.files().len(), 12 + 11);
    }

    #[test]
    fn existing_mp3s_are_only_replaced_after_a_yes() {
        let folder = TestFolder::new("app-replace");
        let ctx = egui::Context::default();
        folder.tone("a.flac", 1.0, &[]);
        folder.tone("b.flac", 1.0, &[]);
        let mine = folder.add("a.mp3", b"mine");
        let mut app = open(&folder, &ctx);

        app.request_convert(&ctx);
        assert_eq!(app.question, Some(Question::Replace(1)));
        assert!(app.task.is_none());

        app.convert(&ctx, false);
        wait(&mut app, &ctx);
        assert_eq!(app.message, "Finished: made 1 MP3 at 320 kbps, skipped 1, beside the FLAC files");
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");

        app.convert(&ctx, true);
        wait(&mut app, &ctx);
        assert_ne!(std::fs::read(&mine).unwrap(), b"mine");
    }

    #[test]
    fn stop_ends_soon_and_leaves_no_unfinished_file() {
        let folder = TestFolder::new("app-stop");
        let ctx = egui::Context::default();
        folder.tone("long.flac", 1800.0, &[]);
        let mut app = open(&folder, &ctx);

        app.request_convert(&ctx);
        std::thread::sleep(Duration::from_millis(200));
        let Some(Task::Converting { stopper, .. }) = &app.task else { panic!("not converting") };
        stopper.store(true, Ordering::Relaxed);
        wait(&mut app, &ctx);
        assert_eq!(app.message, "Stopped: made 0 MP3s at 320 kbps");
        assert_eq!(app.rows[0].status, Status::Waiting);
        assert_eq!(folder.files(), ["long.flac"]);
    }
}
