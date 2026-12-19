use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub fn parse(input: &str) -> Result<Self, String> {
        let bytes = input.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' {
            return Err(format!("invalid color {input:?}: expected #RRGGBB"));
        }
        let r = parse_hex_pair(&bytes[1..3])?;
        let g = parse_hex_pair(&bytes[3..5])?;
        let b = parse_hex_pair(&bytes[5..7])?;
        Ok(Self { r, g, b })
    }

    pub fn quantize_xterm_256(&self) -> u8 {
        const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
        let (ri, rv) = nearest_cube(self.r, &LEVELS);
        let (gi, gv) = nearest_cube(self.g, &LEVELS);
        let (bi, bv) = nearest_cube(self.b, &LEVELS);
        let cube_index = 16 + 36 * ri + 6 * gi + bi;
        let cube_distance = distance(self, rv, gv, bv);

        let mut best_gray_index = 232u8;
        let mut best_gray_distance = distance(self, 8, 8, 8);
        for step in 1..24i32 {
            let value = 8 + 10 * step;
            let candidate = distance(self, value, value, value);
            if candidate < best_gray_distance {
                best_gray_distance = candidate;
                best_gray_index = 232 + step as u8;
            }
        }

        if best_gray_distance < cube_distance {
            best_gray_index
        } else {
            cube_index as u8
        }
    }
}

fn parse_hex_pair(bytes: &[u8]) -> Result<u8, String> {
    let hi = hex_value(bytes[0])?;
    let lo = hex_value(bytes[1])?;
    Ok(hi * 16 + lo)
}

fn hex_value(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid hex digit {:?}", byte as char)),
    }
}

fn nearest_cube(value: u8, levels: &[i32; 6]) -> (i32, i32) {
    let mut best_index = 0i32;
    let mut best_level = levels[0];
    let mut best_distance = (value as i32 - best_level).abs();
    for (index, level) in levels.iter().enumerate().skip(1) {
        let candidate = (value as i32 - *level).abs();
        if candidate < best_distance {
            best_distance = candidate;
            best_index = index as i32;
            best_level = *level;
        }
    }
    (best_index, best_level)
}

fn distance(color: &Color, r: i32, g: i32, b: i32) -> i32 {
    let dr = color.r as i32 - r;
    let dg = color.g as i32 - g;
    let db = color.b as i32 - b;
    dr * dr + dg * dg + db * db
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StyleRole {
    Prompt,
    Text,
    AgentResponse,
    Thinking,
    ToolCall,
    ToolResult,
    Error,
    Stats,
}

impl StyleRole {
    pub const ALL: [StyleRole; 8] = [
        StyleRole::Prompt,
        StyleRole::Text,
        StyleRole::AgentResponse,
        StyleRole::Thinking,
        StyleRole::ToolCall,
        StyleRole::ToolResult,
        StyleRole::Error,
        StyleRole::Stats,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    text: Color,
    thinking: Color,
    tool_call: Color,
    agent_response: Color,
    ansi: bool,
}

impl Theme {
    pub fn from_config(config: &Config, ansi: bool) -> Result<Self, String> {
        let text = Color::parse(&config.text_color)
            .map_err(|error| format!("textColor: {error}"))?;
        let thinking = Color::parse(&config.thinking_text_color)
            .map_err(|error| format!("thinkingTextColor: {error}"))?;
        let tool_call = Color::parse(&config.tool_call_color)
            .map_err(|error| format!("toolCallColor: {error}"))?;
        let agent_response = Color::parse(&config.agent_response_color)
            .map_err(|error| format!("agentResponseColor: {error}"))?;
        Ok(Self {
            text,
            thinking,
            tool_call,
            agent_response,
            ansi,
        })
    }

    pub fn from_colors(
        text: Color,
        thinking: Color,
        tool_call: Color,
        agent_response: Color,
        ansi: bool,
    ) -> Self {
        Self {
            text,
            thinking,
            tool_call,
            agent_response,
            ansi,
        }
    }

    pub fn color(&self, role: StyleRole) -> Color {
        match role {
            StyleRole::Thinking => self.thinking,
            StyleRole::AgentResponse => self.agent_response,
            StyleRole::ToolCall => self.tool_call,
            StyleRole::Prompt
            | StyleRole::Text
            | StyleRole::ToolResult
            | StyleRole::Error
            | StyleRole::Stats => self.text,
        }
    }

    pub fn ansi_enabled(&self) -> bool {
        self.ansi
    }

    pub fn prefix(&self, role: StyleRole) -> String {
        if self.ansi {
            format!("\x1b[38;5;{}m", self.color(role).quantize_xterm_256())
        } else {
            String::new()
        }
    }

    pub fn style(&self, role: StyleRole, text: &str) -> String {
        if self.ansi {
            format!(
                "\x1b[38;5;{}m{text}\x1b[0m",
                self.color(role).quantize_xterm_256()
            )
        } else {
            text.to_owned()
        }
    }
}

pub fn stdout_is_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn stdin_is_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}
