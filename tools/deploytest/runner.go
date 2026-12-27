package deploytest

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
)

type Credential struct {
	UID    uint32
	GID    uint32
	Groups []uint32
}

type RunOptions struct {
	Script     string
	Args       []string
	Dir        string
	Env        map[string]string
	Stdin      string
	Credential *Credential
}

type RunResult struct {
	ExitCode int
	Stdout   string
	Stderr   string
}

type Process struct {
	script  string
	command *exec.Cmd
	stdout  *bytes.Buffer
	stderr  *bytes.Buffer
	waited  bool
	result  RunResult
	err     error
}

func (session *Session) environmentValues(extra map[string]string) (map[string]string, error) {
	if err := validateExtraEnv(extra); err != nil {
		return nil, err
	}
	values := map[string]string{
		"PATH":      session.FakeBinDir + string(os.PathListSeparator) + session.Layout.ShellBinDir,
		"HOME":      session.HomeDir,
		"TMPDIR":    session.TempDir,
		"TMP":       session.TempDir,
		"TEMP":      session.TempDir,
		"LANG":      "C",
		"LC_ALL":    "C",
		"TZ":        "UTC",
		StateDirEnv: session.StateDir,
	}
	for key, value := range session.extraEnv {
		values[key] = value
	}
	for key, value := range extra {
		values[key] = value
	}
	return values, nil
}

func (session *Session) Environment() (map[string]string, error) {
	return session.environmentValues(nil)
}

func environmentSlice(values map[string]string) []string {
	keys := make([]string, 0, len(values))
	for key := range values {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	entries := make([]string, 0, len(keys))
	for _, key := range keys {
		entries = append(entries, key+"="+values[key])
	}
	return entries
}

func processExitCode(state *os.ProcessState) int {
	if state == nil {
		return 1
	}
	if waitStatus, ok := state.Sys().(syscall.WaitStatus); ok && waitStatus.Signaled() {
		return 128 + int(waitStatus.Signal())
	}
	return state.ExitCode()
}

func (session *Session) newCommand(options RunOptions) (*exec.Cmd, *bytes.Buffer, *bytes.Buffer, error) {
	if options.Script == "" {
		return nil, nil, nil, errors.New("script path is required")
	}
	if err := session.Validate(); err != nil {
		return nil, nil, nil, fmt.Errorf("hermetic guard: %w", err)
	}
	environment, err := session.environmentValues(options.Env)
	if err != nil {
		return nil, nil, nil, err
	}
	scriptPath := options.Script
	if !filepath.IsAbs(scriptPath) {
		scriptPath, err = filepath.Abs(scriptPath)
		if err != nil {
			return nil, nil, nil, fmt.Errorf("resolve script %s: %w", options.Script, err)
		}
	}
	scriptInfo, err := os.Stat(scriptPath)
	if err != nil {
		return nil, nil, nil, fmt.Errorf("stat script %s: %w", scriptPath, err)
	}
	if scriptInfo.IsDir() {
		return nil, nil, nil, fmt.Errorf("script %s is a directory", scriptPath)
	}
	dir := options.Dir
	if dir == "" {
		dir = session.WorkDir
	} else if !filepath.IsAbs(dir) {
		dir = filepath.Join(session.WorkDir, dir)
	}
	info, err := os.Stat(dir)
	if err != nil {
		return nil, nil, nil, fmt.Errorf("run directory %s: %w", dir, err)
	}
	if !info.IsDir() {
		return nil, nil, nil, fmt.Errorf("run directory %s is not a directory", dir)
	}
	argv := append([]string{scriptPath}, options.Args...)
	command := exec.Command(session.Layout.Bash, argv...)
	command.Dir = dir
	command.Env = environmentSlice(environment)
	command.Stdin = strings.NewReader(options.Stdin)
	if options.Credential != nil {
		command.SysProcAttr = &syscall.SysProcAttr{Credential: &syscall.Credential{
			Uid:    options.Credential.UID,
			Gid:    options.Credential.GID,
			Groups: append([]uint32(nil), options.Credential.Groups...),
		}}
	}
	stdout := &bytes.Buffer{}
	stderr := &bytes.Buffer{}
	command.Stdout = stdout
	command.Stderr = stderr
	return command, stdout, stderr, nil
}

func (session *Session) Run(options RunOptions) (RunResult, error) {
	process, err := session.Start(options)
	if err != nil {
		return RunResult{}, err
	}
	return process.Wait()
}

func (session *Session) Start(options RunOptions) (*Process, error) {
	command, stdout, stderr, err := session.newCommand(options)
	if err != nil {
		return nil, err
	}
	if err := command.Start(); err != nil {
		return nil, fmt.Errorf("run script %s: %w", options.Script, err)
	}
	return &Process{script: options.Script, command: command, stdout: stdout, stderr: stderr}, nil
}

func (process *Process) Pid() int {
	if process.command.Process == nil {
		return 0
	}
	return process.command.Process.Pid
}

func (process *Process) Signal(signal os.Signal) error {
	if process.command.Process == nil {
		return errors.New("process is not running")
	}
	return process.command.Process.Signal(signal)
}

func (process *Process) Kill() error {
	if process.command.Process == nil {
		return nil
	}
	return process.command.Process.Kill()
}

func (process *Process) Wait() (RunResult, error) {
	if process.waited {
		return process.result, process.err
	}
	process.waited = true
	err := process.command.Wait()
	result := RunResult{Stdout: process.stdout.String(), Stderr: process.stderr.String()}
	if err == nil {
		result.ExitCode = 0
		process.result = result
		return result, nil
	}
	var exitError *exec.ExitError
	if errors.As(err, &exitError) {
		result.ExitCode = processExitCode(exitError.ProcessState)
		process.result = result
		return result, nil
	}
	process.err = fmt.Errorf("run script %s: %w", process.script, err)
	process.result = result
	return result, process.err
}

func (session *Session) RunScript(script string, args ...string) (RunResult, error) {
	return session.Run(RunOptions{Script: script, Args: args})
}
