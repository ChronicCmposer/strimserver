use std::io::{self, Write};

use crate::theme::{StyleRole, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Prompt,
    Thinking,
    AgentResponse,
    ToolCall,
    ToolResult,
    Error,
    Stats,
}

pub struct Renderer<W: Write> {
    writer: W,
    theme: Theme,
    last_section: Option<Section>,
    at_line_start: bool,
    has_output: bool,
}

impl<W: Write> Renderer<W> {
    pub fn new(writer: W, theme: Theme) -> Self {
        Self {
            writer,
            theme,
            last_section: None,
            at_line_start: true,
            has_output: false,
        }
    }

    pub fn into_inner(self) -> W {
        self.writer
    }

    pub fn writer(&self) -> &W {
        &self.writer
    }

    pub fn writer_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn prompt(&mut self) -> io::Result<()> {
        self.enter_section(Section::Prompt)?;
        self.write_styled(StyleRole::Prompt, "> ")?;
        self.writer.flush()
    }

    pub fn thinking(&mut self, token: &str) -> io::Result<()> {
        if token.is_empty() {
            return Ok(());
        }
        self.enter_section(Section::Thinking)?;
        self.write_styled(StyleRole::Thinking, token)?;
        self.writer.flush()
    }

    pub fn agent_response(&mut self, token: &str) -> io::Result<()> {
        if token.is_empty() {
            return Ok(());
        }
        self.enter_section(Section::AgentResponse)?;
        self.write_styled(StyleRole::AgentResponse, token)?;
        self.writer.flush()
    }

    pub fn tool_call(&mut self, name: &str, args: &serde_json::Value) -> io::Result<()> {
        self.enter_section(Section::ToolCall)?;
        let compact = serde_json::to_string(args)
            .map_err(|error| io::Error::other(format!("serialize tool arguments: {error}")))?;
        let arguments = if compact == "{}" || compact == "null" {
            String::new()
        } else {
            compact
        };
        let line = if arguments.is_empty() {
            format!("[{name}]")
        } else {
            format!("[{name}] {arguments}")
        };
        self.write_styled(StyleRole::ToolCall, &line)?;
        self.write_raw("\n")?;
        self.at_line_start = true;
        self.writer.flush()
    }

    pub fn tool_result(&mut self, body: &str) -> io::Result<()> {
        self.enter_section(Section::ToolResult)?;
        if body.is_empty() {
            return self.writer.flush();
        }
        let content = body.strip_suffix('\n').unwrap_or(body);
        for line in content.split('\n') {
            let line = format!("  {line}");
            self.write_styled(StyleRole::ToolResult, &line)?;
            self.write_raw("\n")?;
        }
        self.at_line_start = true;
        self.writer.flush()
    }

    pub fn error(&mut self, token: &str) -> io::Result<()> {
        if token.is_empty() {
            return Ok(());
        }
        self.enter_section(Section::Error)?;
        self.write_styled(StyleRole::Error, token)?;
        self.writer.flush()
    }

    pub fn stats(&mut self, token: &str) -> io::Result<()> {
        if token.is_empty() {
            return Ok(());
        }
        self.enter_section(Section::Stats)?;
        self.write_styled(StyleRole::Stats, token)?;
        self.writer.flush()
    }

    pub fn end_section(&mut self) -> io::Result<()> {
        if self.has_output && !self.at_line_start {
            self.write_raw("\n")?;
            self.at_line_start = true;
        }
        self.last_section = None;
        self.writer.flush()
    }

    pub fn blank_line(&mut self) -> io::Result<()> {
        if self.has_output {
            if !self.at_line_start {
                self.write_raw("\n")?;
            }
            self.write_raw("\n")?;
            self.at_line_start = true;
            self.last_section = None;
        }
        self.writer.flush()
    }

    fn enter_section(&mut self, section: Section) -> io::Result<()> {
        if self.last_section == Some(section) {
            return Ok(());
        }
        if self.has_output {
            if !self.at_line_start {
                self.write_raw("\n")?;
                self.at_line_start = true;
            }
            if needs_blank_line(self.last_section, section) {
                self.write_raw("\n")?;
                self.at_line_start = true;
            }
        }
        self.last_section = Some(section);
        self.has_output = true;
        Ok(())
    }

    fn write_styled(&mut self, role: StyleRole, text: &str) -> io::Result<()> {
        if self.theme.ansi_enabled() {
            let prefix = self.theme.prefix(role);
            self.writer.write_all(prefix.as_bytes())?;
            self.writer.write_all(text.as_bytes())?;
            self.writer.write_all(b"\x1b[0m")?;
        } else {
            self.writer.write_all(text.as_bytes())?;
        }
        if !text.is_empty() {
            self.at_line_start = text.ends_with('\n');
        }
        Ok(())
    }

    fn write_raw(&mut self, text: &str) -> io::Result<()> {
        self.writer.write_all(text.as_bytes())?;
        if !text.is_empty() {
            self.at_line_start = text.ends_with('\n');
        }
        Ok(())
    }
}

fn needs_blank_line(previous: Option<Section>, next: Section) -> bool {
    match (previous, next) {
        (Some(previous), next) if previous == next => false,
        (Some(Section::ToolCall), Section::ToolResult) => false,
        _ => true,
    }
}
