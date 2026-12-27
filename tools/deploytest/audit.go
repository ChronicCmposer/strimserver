package deploytest

import (
	"path/filepath"
	"regexp"
	"sort"
	"strings"
)

type AuditRule string

const (
	RuleAbsoluteHostExecutable AuditRule = "absolute-host-executable"
	RuleHostToolAssumption     AuditRule = "host-tool-assumption"
)

type AuditFinding struct {
	Path   string
	Line   int
	Rule   AuditRule
	Detail string
	Text   string
}

type AuditAllowance struct {
	Path   string
	Rule   AuditRule
	Detail string
}

type AuditAllowlist []AuditAllowance

func (allowlist AuditAllowlist) Allows(finding AuditFinding) bool {
	cleanPath := filepath.ToSlash(filepath.Clean(finding.Path))
	for _, allowance := range allowlist {
		if filepath.ToSlash(filepath.Clean(allowance.Path)) != cleanPath {
			continue
		}
		if allowance.Rule != finding.Rule {
			continue
		}
		if allowance.Detail != finding.Detail {
			continue
		}
		return true
	}
	return false
}

type AuditInput struct {
	Path    string
	Content []byte
}

var absoluteExecutablePattern = regexp.MustCompile(`(?:^|[^A-Za-z0-9_.-])(/(?:usr/(?:local/)?(?:bin|sbin)|bin|sbin)(?:/[A-Za-z0-9_.+@%-]+)*)`)
var functionDefinitionPattern = regexp.MustCompile(`^\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\)`)
var functionKeywordPattern = regexp.MustCompile(`^\s*function\s+([A-Za-z_][A-Za-z0-9_]*)`)
var casePatternPrefixPattern = regexp.MustCompile(`^[ \t]*[^ \t;|&()]+(?:[ \t]*\|[ \t]*[^ \t;|&()]+)*[ \t]*\)`)
var heredocPattern = regexp.MustCompile(`<<(-?)[ \t]*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?`)

var allowedShellWords = buildAllowedShellWords()

func buildAllowedShellWords() map[string]bool {
	words := []string{
		":", ".", "[", "[[", "]]", "alias", "bg", "bind", "break", "builtin", "caller", "case", "cd", "command",
		"compgen", "complete", "compopt", "continue", "coproc", "declare", "dirs", "disown", "do", "done", "echo",
		"elif", "else", "enable", "esac", "eval", "exec", "exit", "export", "false", "fc", "fg", "fi", "for",
		"function", "getopts", "hash", "help", "history", "if", "in", "jobs", "kill", "let", "local", "logout",
		"mapfile", "popd", "printf", "pushd", "pwd", "read", "readarray", "readonly", "return", "select", "set",
		"shift", "shopt", "source", "suspend", "test", "then", "time", "times", "trap", "true", "type", "typeset",
		"ulimit", "umask", "unalias", "unset", "until", "wait", "while", "{", "}", "!", "(( ", "))",
		"awk", "bash", "basename", "busybox", "cat", "chmod", "chown", "cmp", "cp", "cut", "date", "dirname", "env",
		"find", "grep", "head", "hostname", "id", "install", "ln", "ls", "mkdir", "mktemp", "mv", "od", "realpath",
		"rm", "rmdir", "sed", "seq", "sh", "sha256sum", "sleep", "sort", "stat", "tail", "tar", "tee", "timeout",
		"touch", "tr", "uname", "wc", "which", "xz",
	}
	allowed := map[string]bool{}
	for _, word := range words {
		allowed[word] = true
	}
	for _, name := range FakeCommandNames() {
		allowed[name] = true
	}
	return allowed
}

func stripShellComment(line string) string {
	inSingle := false
	inDouble := false
	for index := 0; index < len(line); index++ {
		ch := line[index]
		if ch == '\\' && !inSingle {
			index++
			continue
		}
		if ch == '\'' && !inDouble {
			inSingle = !inSingle
			continue
		}
		if ch == '"' && !inSingle {
			inDouble = !inDouble
			continue
		}
		if ch == '#' && !inSingle && !inDouble {
			if index == 0 || strings.ContainsRune(" \t;|&()", rune(line[index-1])) {
				return line[:index]
			}
		}
	}
	return line
}

func blankSingleQuoted(line string) string {
	var builder strings.Builder
	builder.Grow(len(line))
	inSingle := false
	for index := 0; index < len(line); index++ {
		ch := line[index]
		if ch == '\'' {
			inSingle = !inSingle
			builder.WriteByte(' ')
			continue
		}
		if inSingle {
			builder.WriteByte(' ')
			continue
		}
		builder.WriteByte(ch)
	}
	return builder.String()
}

func blankSingleQuotedState(line string, inSingle *bool) string {
	var builder strings.Builder
	builder.Grow(len(line))
	for index := 0; index < len(line); index++ {
		ch := line[index]
		if ch == '\'' {
			*inSingle = !*inSingle
			builder.WriteByte(' ')
			continue
		}
		if *inSingle {
			builder.WriteByte(' ')
			continue
		}
		builder.WriteByte(ch)
	}
	return builder.String()
}

func blankQuotedState(line string, inSingle *bool, inDouble *bool) string {
	var builder strings.Builder
	builder.Grow(len(line))
	for index := 0; index < len(line); index++ {
		ch := line[index]
		if ch == '\\' && !*inSingle {
			builder.WriteByte(' ')
			if index+1 < len(line) {
				builder.WriteByte(' ')
				index++
			}
			continue
		}
		if ch == '\'' && !*inDouble {
			*inSingle = !*inSingle
			builder.WriteByte(' ')
			continue
		}
		if ch == '"' && !*inSingle {
			*inDouble = !*inDouble
			builder.WriteByte(' ')
			continue
		}
		if *inSingle || *inDouble {
			builder.WriteByte(' ')
			continue
		}
		builder.WriteByte(ch)
	}
	return builder.String()
}

type heredoc struct {
	delimiter string
	stripTabs bool
}

func lineContentAndHeredocs(lines []string) []string {
	result := make([]string, len(lines))
	var active *heredoc
	for index, raw := range lines {
		if active != nil {
			candidate := raw
			if active.stripTabs {
				candidate = strings.TrimLeft(candidate, "\t")
			}
			if candidate == active.delimiter {
				active = nil
			}
			result[index] = ""
			continue
		}
		trimmed := strings.TrimSpace(raw)
		if index == 0 && strings.HasPrefix(trimmed, "#!") {
			result[index] = ""
			continue
		}
		cleaned := stripShellComment(raw)
		result[index] = cleaned
		if match := heredocPattern.FindStringSubmatch(cleaned); match != nil {
			active = &heredoc{delimiter: match[2], stripTabs: match[1] == "-"}
		}
	}
	return result
}

func extractCommandSubstitutions(line string) (string, []string) {
	var outer strings.Builder
	var inner []string
	inSingle := false
	inDouble := false
	for index := 0; index < len(line); index++ {
		ch := line[index]
		if ch == '\\' && !inSingle {
			outer.WriteByte(ch)
			if index+1 < len(line) {
				index++
				outer.WriteByte(line[index])
			}
			continue
		}
		if ch == '\'' && !inDouble {
			inSingle = !inSingle
			outer.WriteByte(ch)
			continue
		}
		if ch == '"' && !inSingle {
			inDouble = !inDouble
			outer.WriteByte(ch)
			continue
		}
		if ch == '$' && index+2 < len(line) && line[index+1] == '(' && line[index+2] == '(' && !inSingle {
			index = skipArithmetic(line, index+1) - 1
			outer.WriteString(" ")
			continue
		}
		if ch == '$' && index+1 < len(line) && line[index+1] == '(' && !inSingle {
			depth := 1
			inQuote := byte(0)
			start := index + 2
			cursor := start
			for cursor < len(line) && depth > 0 {
				current := line[cursor]
				if current == '\\' && inQuote != '\'' {
					cursor += 2
					continue
				}
				if inQuote != 0 {
					if current == inQuote {
						inQuote = 0
					}
					cursor++
					continue
				}
				if current == '\'' || current == '"' {
					inQuote = current
					cursor++
					continue
				}
				if current == '(' {
					depth++
				} else if current == ')' {
					depth--
				}
				cursor++
			}
			end := cursor - 1
			if end < start {
				end = len(line)
			}
			inner = append(inner, line[start:end])
			index = cursor - 1
			outer.WriteString(" ")
			continue
		}
		outer.WriteByte(ch)
	}
	return outer.String(), inner
}

func collectFunctionNames(input AuditInput, names map[string]bool) {
	for _, raw := range strings.Split(strings.ReplaceAll(string(input.Content), "\r\n", "\n"), "\n") {
		if match := functionDefinitionPattern.FindStringSubmatch(raw); match != nil {
			names[match[1]] = true
		}
		if match := functionKeywordPattern.FindStringSubmatch(raw); match != nil {
			names[match[1]] = true
		}
	}
}

func isAssignmentWord(word string) bool {
	equals := strings.IndexByte(word, '=')
	if equals <= 0 {
		return false
	}
	index := 0
	if word[index] != '_' && !(word[index] >= 'A' && word[index] <= 'Z') && !(word[index] >= 'a' && word[index] <= 'z') {
		return false
	}
	index++
	for index < equals {
		ch := word[index]
		if ch == '_' || (ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') {
			index++
			continue
		}
		if ch == '[' {
			closing := strings.IndexByte(word[index:], ']')
			if closing < 0 {
				return false
			}
			index += closing + 1
			continue
		}
		if ch == '+' && index+1 == equals {
			index++
			continue
		}
		return false
	}
	return index == equals
}

func skipArithmetic(line string, start int) int {
	depth := 0
	index := start
	for index < len(line) {
		ch := line[index]
		if ch == '(' {
			depth++
		} else if ch == ')' {
			depth--
			if depth <= 0 {
				return index + 1
			}
		}
		index++
	}
	return len(line)
}

func readShellWord(line string, start int) (string, int) {
	var builder strings.Builder
	index := start
	inSingle := false
	inDouble := false
	for index < len(line) {
		ch := line[index]
		if inSingle {
			if ch == '\'' {
				inSingle = false
			} else {
				builder.WriteByte(ch)
			}
			index++
			continue
		}
		if inDouble {
			if ch == '\\' && index+1 < len(line) {
				index++
				builder.WriteByte(line[index])
				index++
				continue
			}
			if ch == '"' {
				inDouble = false
				index++
				continue
			}
			builder.WriteByte(ch)
			index++
			continue
		}
		if ch == '\\' && index+1 < len(line) {
			index++
			builder.WriteByte(line[index])
			index++
			continue
		}
		if ch == '\'' {
			inSingle = true
			index++
			continue
		}
		if ch == '"' {
			inDouble = true
			index++
			continue
		}
		if strings.ContainsRune(" \t;|&()<>", rune(ch)) {
			break
		}
		builder.WriteByte(ch)
		index++
	}
	return builder.String(), index
}

func scanLineCommands(line string, functions map[string]bool, lineNumber int, path string, rawLine string, findings *[]AuditFinding, startCommand bool) {
	if caseMatch := casePatternPrefixPattern.FindStringIndex(line); caseMatch != nil {
		line = " " + line[caseMatch[1]:]
	}
	outer, substitutions := extractCommandSubstitutions(line)
	for _, substitution := range substitutions {
		scanLineCommands(blankSingleQuoted(substitution), functions, lineNumber, path, rawLine, findings, true)
	}
	line = outer
	atCommandStart := startCommand
	index := 0
	for index < len(line) {
		ch := line[index]
		if ch == ' ' || ch == '\t' || ch == '\r' {
			index++
			continue
		}
		if !atCommandStart {
			if ch == '\'' {
				index++
				for index < len(line) && line[index] != '\'' {
					index++
				}
				if index < len(line) {
					index++
				}
				continue
			}
			if ch == '"' {
				index++
				for index < len(line) && line[index] != '"' {
					if line[index] == '\\' && index+1 < len(line) {
						index++
					}
					index++
				}
				if index < len(line) {
					index++
				}
				continue
			}
			if ch == '\\' && index+1 < len(line) {
				index += 2
				continue
			}
			if ch == '(' && index+1 < len(line) && line[index+1] == '(' {
				index = skipArithmetic(line, index)
				continue
			}
			if ch == '<' || ch == '>' {
				index++
				for index < len(line) && (line[index] == '<' || line[index] == '>') {
					index++
				}
				if index < len(line) && line[index] == '&' {
					index++
					for index < len(line) && ((line[index] >= '0' && line[index] <= '9') || line[index] == '-') {
						index++
					}
					continue
				}
				if index < len(line) && !strings.ContainsRune(" \t;|&()<>", rune(line[index])) {
					_, next := readShellWord(line, index)
					index = next
				}
				continue
			}
			if ch == ';' || ch == '&' || ch == '|' || ch == '\n' {
				atCommandStart = true
				index++
				continue
			}
			index++
			continue
		}
		if ch == '(' && index+1 < len(line) && line[index+1] == '(' {
			index = skipArithmetic(line, index)
			atCommandStart = false
			continue
		}
		if ch == ';' || ch == '&' || ch == '|' || ch == '(' || ch == ')' || ch == '{' || ch == '}' {
			index++
			continue
		}
		if ch == '<' || ch == '>' || (ch >= '0' && ch <= '9' && index+1 < len(line) && (line[index+1] == '<' || line[index+1] == '>')) {
			if ch >= '0' && ch <= '9' {
				for index < len(line) && line[index] >= '0' && line[index] <= '9' {
					index++
				}
			}
			for index < len(line) && (line[index] == '<' || line[index] == '>') {
				index++
			}
			if index < len(line) && line[index] == '&' {
				index++
				for index < len(line) && ((line[index] >= '0' && line[index] <= '9') || line[index] == '-') {
					index++
				}
				continue
			}
			if index < len(line) && !strings.ContainsRune(" \t;|&()<>", rune(line[index])) {
				_, next := readShellWord(line, index)
				index = next
			}
			continue
		}
		if ch == '\\' && index+1 >= len(line) {
			index++
			continue
		}
		word, next := readShellWord(line, index)
		if word == "" {
			index++
			continue
		}
		if next < len(line) && line[next] == ')' {
			index = next + 1
			continue
		}
		if isAssignmentWord(word) {
			index = next
			continue
		}
		if word == "!" || word == "if" || word == "then" || word == "elif" || word == "else" || word == "while" || word == "until" || word == "do" || word == "time" {
			index = next
			continue
		}
		if word == "for" || word == "case" || word == "select" || word == "in" {
			atCommandStart = false
			index = next
			continue
		}
		if strings.HasPrefix(word, "-") || strings.HasPrefix(word, "$") || strings.ContainsRune(word, '/') {
			atCommandStart = false
			index = next
			continue
		}
		if !allowedShellWords[word] && !functions[word] {
			*findings = append(*findings, AuditFinding{
				Path:   path,
				Line:   lineNumber,
				Rule:   RuleHostToolAssumption,
				Detail: word,
				Text:   strings.TrimSpace(rawLine),
			})
		}
		atCommandStart = false
		index = next
	}
}

func scanInput(input AuditInput, functions map[string]bool) []AuditFinding {
	var findings []AuditFinding
	lines := strings.Split(strings.ReplaceAll(string(input.Content), "\r\n", "\n"), "\n")
	cleaned := lineContentAndHeredocs(lines)
	inSingleAbs := false
	inDoubleAbs := false
	inSingleCommand := false
	continued := false
	for index, line := range cleaned {
		if strings.TrimSpace(line) == "" {
			continued = false
			continue
		}
		lineNumber := index + 1
		rawLine := lines[index]
		unquoted := blankQuotedState(line, &inSingleAbs, &inDoubleAbs)
		matches := absoluteExecutablePattern.FindAllStringSubmatchIndex(unquoted, -1)
		for _, match := range matches {
			if len(match) < 4 {
				continue
			}
			detail := unquoted[match[2]:match[3]]
			findings = append(findings, AuditFinding{
				Path:   input.Path,
				Line:   lineNumber,
				Rule:   RuleAbsoluteHostExecutable,
				Detail: detail,
				Text:   strings.TrimSpace(rawLine),
			})
		}
		commandLine := blankSingleQuotedState(line, &inSingleCommand)
		scanLineCommands(commandLine, functions, lineNumber, input.Path, rawLine, &findings, !continued)
		trimmed := strings.TrimRight(line, " \t")
		backslashes := 0
		for position := len(trimmed) - 1; position >= 0 && trimmed[position] == '\\'; position-- {
			backslashes++
		}
		continued = backslashes%2 == 1
	}
	return findings
}

func AuditScripts(inputs []AuditInput, allowlist AuditAllowlist) []AuditFinding {
	functions := map[string]bool{}
	for _, input := range inputs {
		collectFunctionNames(input, functions)
	}
	var findings []AuditFinding
	for _, input := range inputs {
		for _, finding := range scanInput(input, functions) {
			if allowlist.Allows(finding) {
				continue
			}
			findings = append(findings, finding)
		}
	}
	sort.SliceStable(findings, func(left, right int) bool {
		if findings[left].Path != findings[right].Path {
			return findings[left].Path < findings[right].Path
		}
		if findings[left].Line != findings[right].Line {
			return findings[left].Line < findings[right].Line
		}
		if findings[left].Rule != findings[right].Rule {
			return findings[left].Rule < findings[right].Rule
		}
		return findings[left].Detail < findings[right].Detail
	})
	return findings
}

func AuditScript(path string, content []byte, allowlist AuditAllowlist) []AuditFinding {
	return AuditScripts([]AuditInput{{Path: path, Content: content}}, allowlist)
}
