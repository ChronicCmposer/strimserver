package deploytest

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

var fakeCommandSet = map[string]bool{
	"apt":              true,
	"apt-get":          true,
	"aws":              true,
	"blkid":            true,
	"chown":            true,
	"cpio":             true,
	"ctr":              true,
	"curl":             true,
	"depmod":           true,
	"dkms":             true,
	"dnf":              true,
	"dpkg":             true,
	"ffmpeg":           true,
	"ffprobe":          true,
	"findmnt":          true,
	"flock":            true,
	"fuser":            true,
	"git":              true,
	"gh":               true,
	"hostnamectl":      true,
	"journalctl":       true,
	"jq":               true,
	"kubectl":          true,
	"lsblk":            true,
	"lsmod":            true,
	"mkfs.ext4":        true,
	"modinfo":          true,
	"modprobe":         true,
	"mountpoint":       true,
	"nc":               true,
	"nvidia-ctk":       true,
	"nvidia-smi":       true,
	"nvidia-uninstall": true,
	"openssl":          true,
	"pgrep":            true,
	"python3":          true,
	"realpath":         true,
	"rmmod":            true,
	"rpm":              true,
	"rpm2cpio":         true,
	"rsync":            true,
	"scp":              true,
	"sleep":            true,
	"ssh":              true,
	"sudo":             true,
	"swapon":           true,
	"systemctl":        true,
	"tee":              true,
	"uname":            true,
	"usermod":          true,
	"wget":             true,
}

func FakeCommandNames() []string {
	names := make([]string, 0, len(fakeCommandSet))
	for name := range fakeCommandSet {
		names = append(names, name)
	}
	sort.Strings(names)
	return names
}

func IsFakeCommand(name string) bool {
	return fakeCommandSet[name]
}

func FakeMain(args []string, stdin io.Reader, stdout io.Writer, stderr io.Writer) int {
	signal.Ignore(syscall.SIGPIPE)
	if len(args) == 0 {
		fmt.Fprintln(stderr, "fakecmd: argv[0] is missing")
		return 127
	}
	name := filepath.Base(args[0])
	if !IsFakeCommand(name) {
		fmt.Fprintf(stderr, "fakecmd: unknown command %q\n", name)
		return 127
	}
	runtime, err := OpenRuntime(os.Getenv(StateDirEnv))
	if err != nil {
		fmt.Fprintf(stderr, "fakecmd: %v\n", err)
		return 1
	}
	sequence, err := runtime.NextSequence()
	if err != nil {
		fmt.Fprintf(stderr, "fakecmd: %v\n", err)
		return 1
	}
	cwd, err := os.Getwd()
	if err != nil {
		cwd = ""
	}
	commandArgs := append([]string(nil), args[1:]...)
	exitCode := dispatchFake(runtime, name, commandArgs, stdin, stdout, stderr)
	record := CallRecord{
		Seq:      sequence,
		Command:  name,
		Argv0:    args[0],
		Args:     commandArgs,
		Cwd:      cwd,
		Pid:      os.Getpid(),
		ExitCode: exitCode,
	}
	if err := runtime.AppendCall(record); err != nil {
		fmt.Fprintf(stderr, "fakecmd: %v\n", err)
		return 1
	}
	return exitCode
}

func dispatchFake(runtime *Runtime, name string, args []string, stdin io.Reader, stdout io.Writer, stderr io.Writer) int {
	scenario := runtime.Scenario
	if response, ok := lookupResponse(scenario, name, args); ok {
		return emitResponse(response, stdout, stderr)
	}
	switch name {
	case "sudo":
		return handleSudo(runtime, args, stdin, stdout, stderr)
	case "systemctl":
		return handleSystemctl(runtime, args, stdout, stderr)
	case "flock":
		return handleFlock(args, stdout, stderr)
	case "pgrep":
		return 1
	case "mountpoint":
		if hasFlag(args, "-q") || hasFlag(args, "--quiet") {
			return 0
		}
		for _, arg := range args {
			if !strings.HasPrefix(arg, "-") {
				fmt.Fprintf(stdout, "%s is a mountpoint\n", arg)
				break
			}
		}
		return 0
	case "journalctl":
		if hasFlag(args, "--show-cursor") {
			fmt.Fprintln(stdout, "-- cursor: s=fakecursor;c=1")
		}
		return 0
	case "chown":
		return 0
	case "realpath":
		return handleRealpath(args, stdout, stderr)
	case "uname":
		return handleUname(runtime, args, stdout)
	case "sleep":
		return 0
	case "curl":
		return handleCurl(runtime, args, stdout)
	case "tee":
		return handleTee(runtime, args, stdin, stdout, stderr)
	case "ctr":
		return handleCtr(runtime, args, stdout, stderr)
	case "modinfo":
		return handleModinfo(runtime, args, stdout, stderr)
	case "lsmod":
		return handleLsmod(runtime, stdout)
	case "rpm":
		return handleRPM(runtime, args, stdout, stderr)
	case "dnf":
		return handleDNF(runtime, args, stdout, stderr)
	case "modprobe":
		return handleModprobe(runtime, args, stdout, stderr)
	case "rmmod":
		return handleRmmod(runtime, args, stdout, stderr)
	case "depmod":
		return handleDepmod(runtime, args, stdout, stderr)
	case "fuser":
		return handleFuser(runtime, args, stdout, stderr)
	case "nvidia-uninstall":
		return handleNvidiaUninstall(runtime, args, stdout, stderr)
	case "dkms":
		return handleDKMS(runtime, args, stdout, stderr)
	case "rpm2cpio":
		return handleRpm2Cpio(runtime, args, stdout, stderr)
	case "cpio":
		return handleCpio(runtime, args, stdin, stdout, stderr)
	case "nvidia-ctk":
		return handleNvidiaCtk(runtime, args, stdout, stderr)
	case "nvidia-smi":
		return handleNvidiaSmi(runtime, args, stdout, stderr)
	case "hostnamectl":
		return handleHostnamectl(runtime, args, stderr)
	}
	return 0
}

func emitResponse(response Response, stdout io.Writer, stderr io.Writer) int {
	if response.Stdout != "" {
		fmt.Fprint(stdout, response.Stdout)
	}
	if response.Stderr != "" {
		fmt.Fprint(stderr, response.Stderr)
	}
	return response.ExitCode
}

func lookupResponse(scenario Scenario, name string, args []string) (Response, bool) {
	for _, rule := range scenario.ResponseRules {
		if rule.Command != name {
			continue
		}
		if !hasArgsPrefix(args, rule.ArgsPrefix) || !hasArgsSuffix(args, rule.ArgsSuffix) {
			continue
		}
		return rule.Response, true
	}
	response, ok := scenario.Responses[name]
	return response, ok
}

func hasArgsPrefix(args []string, prefix []string) bool {
	if len(prefix) > len(args) {
		return false
	}
	for index := range prefix {
		if args[index] != prefix[index] {
			return false
		}
	}
	return true
}

func hasArgsSuffix(args []string, suffix []string) bool {
	if len(suffix) > len(args) {
		return false
	}
	offset := len(args) - len(suffix)
	for index := range suffix {
		if args[offset+index] != suffix[index] {
			return false
		}
	}
	return true
}

func hasFlag(args []string, flag string) bool {
	for _, arg := range args {
		if arg == flag {
			return true
		}
	}
	return false
}

type sudoPlan struct {
	command string
	args    []string
}

func parseSudoArgs(args []string) (sudoPlan, error) {
	index := 0
	for index < len(args) {
		arg := args[index]
		if arg == "--" {
			index++
			break
		}
		if !strings.HasPrefix(arg, "-") || arg == "-" {
			break
		}
		switch arg {
		case "-u", "-g", "-C", "-p", "-r", "-t", "-T", "-D", "-R", "-h":
			index += 2
		default:
			index++
		}
	}
	if index >= len(args) {
		return sudoPlan{}, errors.New("sudo: missing command")
	}
	plan := sudoPlan{command: args[index], args: append([]string(nil), args[index+1:]...)}
	base := filepath.Base(plan.command)
	if base == "install" {
		plan.args = stripOwnershipFlags(plan.args)
	}
	return plan, nil
}

func stripOwnershipFlags(args []string) []string {
	filtered := make([]string, 0, len(args))
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case arg == "-o" || arg == "-g":
			index++
		case strings.HasPrefix(arg, "-o=") || strings.HasPrefix(arg, "-g="):
		default:
			filtered = append(filtered, arg)
		}
	}
	return filtered
}

func handleSudo(runtime *Runtime, args []string, stdin io.Reader, stdout io.Writer, stderr io.Writer) int {
	plan, err := parseSudoArgs(args)
	if err != nil {
		fmt.Fprintln(stderr, err.Error())
		return 1
	}
	if filepath.Base(plan.command) == "chown" {
		return 0
	}
	if code, handled := handleSudoDriver(runtime, plan, stdin, stdout, stderr); handled {
		return code
	}
	path, err := resolveCommand(plan.command)
	if err != nil {
		fmt.Fprintf(stderr, "sudo: %v\n", err)
		return 127
	}
	remapped := remapHostPaths(runtime, plan.args)
	command := exec.Command(path, remapped...)
	command.Stdin = stdin
	command.Stdout = stdout
	command.Stderr = stderr
	command.Env = append(os.Environ(), "DEPLOYTEST_SUDO_ACTIVE=1")
	if err := command.Run(); err != nil {
		var exitError *exec.ExitError
		if errors.As(err, &exitError) {
			return exitError.ExitCode()
		}
		fmt.Fprintf(stderr, "sudo: %v\n", err)
		return 126
	}
	return 0
}

func resolveCommand(command string) (string, error) {
	pathEnv := os.Getenv("PATH")
	dirs := filepath.SplitList(pathEnv)
	if strings.ContainsRune(command, '/') {
		candidate := filepath.Clean(command)
		if !pathContainsPath(dirs, candidate) {
			return "", fmt.Errorf("executable %q is outside the sanitized PATH", command)
		}
		if err := checkExecutable(candidate); err != nil {
			return "", err
		}
		return candidate, nil
	}
	for _, dir := range dirs {
		if dir == "" {
			continue
		}
		candidate := filepath.Join(dir, command)
		if err := checkExecutable(candidate); err == nil {
			return candidate, nil
		}
	}
	return "", fmt.Errorf("command %q not found on PATH", command)
}

func pathContainsPath(dirs []string, candidate string) bool {
	for _, dir := range dirs {
		if dir == "" {
			continue
		}
		cleanDir := filepath.Clean(dir)
		relative, err := filepath.Rel(cleanDir, candidate)
		if err != nil {
			continue
		}
		if relative == "." || strings.HasPrefix(relative, "..") || filepath.IsAbs(relative) {
			continue
		}
		return true
	}
	return false
}

func checkExecutable(path string) error {
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	if info.IsDir() {
		return fmt.Errorf("%s is a directory", path)
	}
	if info.Mode().Perm()&0o111 == 0 {
		return fmt.Errorf("%s is not executable", path)
	}
	return nil
}

func handleFlock(args []string, stdout io.Writer, stderr io.Writer) int {
	unlock := false
	nonblock := false
	index := 0
	for index < len(args) {
		arg := args[index]
		if !strings.HasPrefix(arg, "-") || arg == "-" {
			break
		}
		switch arg {
		case "-u", "--unlock":
			unlock = true
			index++
		case "-n", "--nonblock":
			nonblock = true
			index++
		case "-w", "--wait", "-E", "--conflict-exit-code":
			index += 2
		case "--":
			index++
			goto parsed
		default:
			index++
		}
	}
parsed:
	if index >= len(args) {
		fmt.Fprintln(stderr, "flock: missing file descriptor")
		return 1
	}
	fdText := args[index]
	fd, err := strconv.Atoi(fdText)
	if err != nil {
		fmt.Fprintf(stderr, "flock: unsupported target %q\n", fdText)
		return 1
	}
	operation := syscall.LOCK_EX
	if unlock {
		operation = syscall.LOCK_UN
	} else if nonblock {
		operation |= syscall.LOCK_NB
	}
	if err := syscall.Flock(fd, operation); err != nil {
		if errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EAGAIN) {
			return 1
		}
		fmt.Fprintf(stderr, "flock: %v\n", err)
		return 1
	}
	return 0
}

type systemctlCall struct {
	verb       string
	quiet      bool
	now        bool
	valueOnly  bool
	properties []string
	units      []string
}

var systemctlValueOptions = map[string]bool{
	"-n":          true,
	"--lines":     true,
	"-o":          true,
	"--output":    true,
	"-t":          true,
	"--type":      true,
	"--state":     true,
	"--signal":    true,
	"--root":      true,
	"--machine":   true,
	"--kill-whom": true,
}

func parseSystemctlArgs(args []string) systemctlCall {
	call := systemctlCall{}
	for index := 0; index < len(args); index++ {
		arg := args[index]
		if arg == "--" {
			call.units = append(call.units, args[index+1:]...)
			break
		}
		if strings.HasPrefix(arg, "-") && arg != "-" {
			switch {
			case arg == "--quiet" || arg == "-q":
				call.quiet = true
			case arg == "--now":
				call.now = true
			case arg == "--value":
				call.valueOnly = true
			case arg == "--property" || arg == "-p":
				if index+1 < len(args) {
					index++
					call.properties = append(call.properties, args[index])
				}
			case strings.HasPrefix(arg, "--property="):
				call.properties = append(call.properties, strings.TrimPrefix(arg, "--property="))
			case systemctlValueOptions[arg]:
				index++
			default:
			}
			continue
		}
		if call.verb == "" {
			call.verb = arg
		} else {
			call.units = append(call.units, arg)
		}
	}
	return call
}

func handleSystemctl(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	call := parseSystemctlArgs(args)
	switch call.verb {
	case "", "daemon-reload", "daemon-reexec", "reset-failed", "preset":
		return 0
	case "is-active":
		return systemctlIsActive(runtime, call, stdout)
	case "is-enabled":
		return systemctlIsEnabled(runtime, call, stdout)
	case "cat":
		return systemctlCat(runtime, call, stdout, stderr)
	case "show":
		return systemctlShow(runtime, call, stdout)
	case "status":
		return systemctlStatus(runtime, call, stdout)
	case "start", "restart", "try-restart", "reload", "reload-or-restart":
		return systemctlSetActive(runtime, call, true, stderr)
	case "stop":
		return systemctlSetActive(runtime, call, false, stderr)
	case "enable":
		return systemctlSetEnabled(runtime, call, true)
	case "disable":
		return systemctlSetEnabled(runtime, call, false)
	default:
		return 0
	}
}

func systemctlIsActive(runtime *Runtime, call systemctlCall, stdout io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		return 1
	}
	if len(call.units) == 0 {
		return 1
	}
	exitCode := 0
	for _, unit := range call.units {
		entry := state.SystemctlUnits[unit]
		active := entry.Exists && entry.Active
		if !call.quiet {
			if active {
				fmt.Fprintln(stdout, "active")
			} else {
				fmt.Fprintln(stdout, "inactive")
			}
		}
		if !active {
			exitCode = 3
		}
	}
	return exitCode
}

func systemctlIsEnabled(runtime *Runtime, call systemctlCall, stdout io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		return 1
	}
	if len(call.units) == 0 {
		return 1
	}
	exitCode := 0
	for _, unit := range call.units {
		entry := state.SystemctlUnits[unit]
		if !call.quiet {
			switch {
			case !entry.Exists:
				fmt.Fprintln(stdout, "not-found")
			case entry.Enabled:
				fmt.Fprintln(stdout, "enabled")
			default:
				fmt.Fprintln(stdout, "disabled")
			}
		}
		if !entry.Exists {
			exitCode = 4
		} else if !entry.Enabled {
			exitCode = 1
		}
	}
	return exitCode
}

func systemctlUnitContent(unit string, entry SystemctlUnit) string {
	if entry.FragmentPath != "" {
		return entry.FragmentPath
	}
	return "/etc/systemd/system/" + unit
}

func systemctlCat(runtime *Runtime, call systemctlCall, stdout io.Writer, stderr io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		return 1
	}
	if len(call.units) == 0 {
		return 1
	}
	exitCode := 0
	for _, unit := range call.units {
		entry, ok := state.SystemctlUnits[unit]
		if !ok || !entry.Exists {
			fmt.Fprintf(stderr, "No files found for %s.\n", unit)
			exitCode = 1
			continue
		}
		fmt.Fprintf(stdout, "# %s\n[Unit]\nDescription=%s\n", systemctlUnitContent(unit, entry), unit)
	}
	return exitCode
}

func systemctlShow(runtime *Runtime, call systemctlCall, stdout io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		return 1
	}
	if len(call.units) == 0 {
		return 1
	}
	unit := call.units[0]
	entry := state.SystemctlUnits[unit]
	properties := call.properties
	if len(properties) == 0 {
		properties = []string{"LoadState", "ActiveState", "SubState", "UnitFileState", "FragmentPath"}
	}
	for _, property := range properties {
		value := systemctlPropertyValue(unit, entry, property)
		if call.valueOnly {
			fmt.Fprintln(stdout, value)
		} else {
			fmt.Fprintf(stdout, "%s=%s\n", property, value)
		}
	}
	return 0
}

func systemctlPropertyValue(unit string, entry SystemctlUnit, property string) string {
	if entry.Properties != nil {
		if value, ok := entry.Properties[property]; ok {
			return value
		}
	}
	switch property {
	case "LoadState":
		if entry.Exists {
			return "loaded"
		}
		return "not-found"
	case "ActiveState":
		if entry.Exists && entry.Active {
			return "active"
		}
		return "inactive"
	case "SubState":
		if entry.Exists && entry.Active {
			return "running"
		}
		return "dead"
	case "UnitFileState":
		if entry.Enabled {
			return "enabled"
		}
		return "disabled"
	case "FragmentPath":
		if entry.Exists {
			return systemctlUnitContent(unit, entry)
		}
		return ""
	case "InvocationID":
		if entry.Exists && entry.Active {
			return "0123456789abcdef0123456789abcdef"
		}
		return ""
	default:
		return ""
	}
}

func systemctlStatus(runtime *Runtime, call systemctlCall, stdout io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		return 1
	}
	if len(call.units) == 0 {
		return 1
	}
	unit := call.units[0]
	entry := state.SystemctlUnits[unit]
	stateText := "inactive (dead)"
	if entry.Exists && entry.Active {
		stateText = "active (running)"
	}
	if !call.quiet {
		fmt.Fprintf(stdout, "* %s\n   Active: %s\n", unit, stateText)
	}
	if entry.Exists && entry.Active {
		return 0
	}
	return 3
}

func systemctlSetActive(runtime *Runtime, call systemctlCall, active bool, stderr io.Writer) int {
	if len(call.units) == 0 {
		return 0
	}
	for _, unit := range call.units {
		if active && systemctlShouldBlock(runtime, unit) {
			if err := systemctlWaitBlock(runtime, unit); err != nil {
				fmt.Fprintf(stderr, "systemctl: %v\n", err)
				return 1
			}
		}
		state, readErr := runtime.ReadState()
		if readErr != nil {
			return 1
		}
		current := state.SystemctlUnits[unit]
		if active && current.StartExitCode != 0 {
			return current.StartExitCode
		}
		if !active && current.StopStuck && current.Exists && current.Active {
			continue
		}
		err := runtime.UpdateState(func(state *State) error {
			entry := state.SystemctlUnits[unit]
			if active {
				entry.Exists = true
			}
			if entry.Exists || !active {
				entry.Active = active
			}
			state.SystemctlUnits[unit] = entry
			return nil
		}, StateEvent{Kind: "systemctl", Key: unit, Value: activeValue(active), Command: "systemctl"})
		if err != nil {
			return 1
		}
	}
	return 0
}

func systemctlSetEnabled(runtime *Runtime, call systemctlCall, enabled bool) int {
	if len(call.units) == 0 {
		return 0
	}
	for _, unit := range call.units {
		err := runtime.UpdateState(func(state *State) error {
			entry := state.SystemctlUnits[unit]
			if enabled {
				entry.Exists = true
			}
			if entry.Exists || !enabled {
				entry.Enabled = enabled
			}
			if call.now {
				if enabled {
					entry.Exists = true
					entry.Active = true
				} else if entry.Exists {
					entry.Active = false
				}
			}
			state.SystemctlUnits[unit] = entry
			return nil
		}, StateEvent{Kind: "systemctl", Key: unit, Value: enabledValue(enabled, call.now), Command: "systemctl"})
		if err != nil {
			return 1
		}
	}
	return 0
}

func systemctlShouldBlock(runtime *Runtime, unit string) bool {
	if runtime.Scenario.Systemctl == nil {
		return false
	}
	for _, blocked := range runtime.Scenario.Systemctl.BlockStarts {
		if blocked == unit {
			return true
		}
	}
	return false
}

func systemctlWaitBlock(runtime *Runtime, unit string) error {
	if err := runtime.RecordStateEvent(StateEvent{Kind: "systemctl_blocked", Key: unit, Value: "start", Command: "systemctl"}); err != nil {
		return err
	}
	return waitForBlockRelease(runtime, "systemctl", unit)
}

func waitForBlockRelease(runtime *Runtime, scope string, key string) error {
	releasePath := blockReleasePath(runtime.StateDir, scope, key)
	deadline := time.Now().Add(5 * time.Second)
	for {
		if _, err := os.Stat(releasePath); err == nil {
			return nil
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("blocked %s %s was not released", scope, key)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func activeValue(active bool) string {
	if active {
		return "active"
	}
	return "inactive"
}

func enabledValue(enabled bool, now bool) string {
	value := "disabled"
	if enabled {
		value = "enabled"
	}
	if now {
		if enabled {
			value += "+active"
		} else {
			value += "+inactive"
		}
	}
	return value
}

func handleRealpath(args []string, stdout io.Writer, stderr io.Writer) int {
	canonicalizeMissing := false
	canonicalizeExisting := false
	quiet := false
	var operands []string
	parsing := true
	for _, arg := range args {
		if parsing && arg == "--" {
			parsing = false
			continue
		}
		if parsing && strings.HasPrefix(arg, "-") && arg != "-" {
			switch arg {
			case "-m", "--canonicalize-missing":
				canonicalizeMissing = true
			case "-e", "--canonicalize-existing":
				canonicalizeExisting = true
			case "-q", "--quiet":
				quiet = true
			default:
				fmt.Fprintf(stderr, "realpath: invalid option %q\n", arg)
				return 1
			}
			continue
		}
		operands = append(operands, arg)
	}
	if len(operands) == 0 {
		fmt.Fprintln(stderr, "realpath: missing operand")
		return 1
	}
	allowMissing := canonicalizeMissing && !canonicalizeExisting
	exitCode := 0
	for _, operand := range operands {
		resolved, err := canonicalizePath(operand, allowMissing)
		if err != nil {
			if !quiet {
				fmt.Fprintf(stderr, "realpath: %s: %v\n", operand, err)
			}
			exitCode = 1
			continue
		}
		fmt.Fprintln(stdout, resolved)
	}
	return exitCode
}

func canonicalizePath(input string, allowMissing bool) (string, error) {
	if input == "" {
		return "", errors.New("empty path")
	}
	absolute := input
	if !filepath.IsAbs(absolute) {
		cwd, err := os.Getwd()
		if err != nil {
			return "", err
		}
		absolute = filepath.Join(cwd, absolute)
	}
	cleaned := filepath.Clean(absolute)
	if !allowMissing {
		resolved, err := filepath.EvalSymlinks(cleaned)
		if err != nil {
			return "", err
		}
		return filepath.Abs(resolved)
	}
	prefix := cleaned
	var remainder []string
	for {
		if _, err := filepath.EvalSymlinks(prefix); err == nil {
			break
		}
		parent := filepath.Dir(prefix)
		if parent == prefix {
			break
		}
		remainder = append([]string{filepath.Base(prefix)}, remainder...)
		prefix = parent
	}
	resolvedPrefix, err := filepath.EvalSymlinks(prefix)
	if err != nil {
		return "", err
	}
	result := resolvedPrefix
	for _, part := range remainder {
		result = filepath.Join(result, part)
	}
	return filepath.Clean(result), nil
}

var hostPathPrefixes = []string{"/etc", "/var", "/run", "/usr/local", "/usr/bin", "/usr/sbin", "/usr/src", "/usr/lib", "/bin", "/sbin", "/lib"}

func remapHostPaths(runtime *Runtime, args []string) []string {
	if runtime.Scenario.Sysroot == "" {
		return args
	}
	remapped := make([]string, len(args))
	for index, arg := range args {
		remapped[index] = remapHostArg(runtime, arg)
	}
	return remapped
}

func remapHostArg(runtime *Runtime, arg string) string {
	remapped := remapRuntimeHostPath(runtime, arg)
	if remapped != arg {
		return remapped
	}
	if index := strings.IndexByte(arg, '='); index > 0 && filepath.IsAbs(arg[index+1:]) {
		value := remapRuntimeHostPath(runtime, arg[index+1:])
		if value != arg[index+1:] {
			return arg[:index+1] + value
		}
	}
	return arg
}

func remapRuntimeHostPath(runtime *Runtime, path string) string {
	if runtime.Scenario.Sysroot == "" || !filepath.IsAbs(path) {
		return path
	}
	clean := filepath.Clean(path)
	sessionRoot := filepath.Clean(filepath.Dir(runtime.StateDir))
	if clean == sessionRoot || strings.HasPrefix(clean, sessionRoot+string(os.PathSeparator)) {
		return path
	}
	return remapHostPath(runtime.Scenario.Sysroot, path)
}

func remapHostPath(sysroot string, path string) string {
	if sysroot == "" || !filepath.IsAbs(path) {
		return path
	}
	clean := filepath.Clean(path)
	for _, prefix := range hostPathPrefixes {
		if clean == prefix || strings.HasPrefix(clean, prefix+"/") {
			return filepath.Clean(sysroot + clean)
		}
	}
	return path
}

const (
	defaultKernelRelease = "5.10.240-217.935.amzn2.x86_64"
	defaultMachine       = "x86_64"
	defaultDriverVersion = "620.70.06"
	defaultComputeCap    = "7.5"
	defaultCDIOutput     = "{\"cdiVersion\":\"0.5.0\",\"devices\":[],\"containerEdits\":{}}\n"
)

func scenarioUname(runtime *Runtime) (string, string) {
	machine := defaultMachine
	release := defaultKernelRelease
	if runtime.Scenario.Uname != nil {
		if runtime.Scenario.Uname.Machine != "" {
			machine = runtime.Scenario.Uname.Machine
		}
		if runtime.Scenario.Uname.Release != "" {
			release = runtime.Scenario.Uname.Release
		}
	}
	return machine, release
}

func scenarioDriverVersion(runtime *Runtime) string {
	if runtime.Scenario.Driver != nil && runtime.Scenario.Driver.DriverVersion != "" {
		return runtime.Scenario.Driver.DriverVersion
	}
	if runtime.Scenario.Nvidia != nil && runtime.Scenario.Nvidia.DriverVersion != "" {
		return runtime.Scenario.Nvidia.DriverVersion
	}
	return defaultDriverVersion
}

func scenarioDriverVersionFromScenario(scenario Scenario) string {
	if scenario.Driver != nil && scenario.Driver.DriverVersion != "" {
		return scenario.Driver.DriverVersion
	}
	if scenario.Nvidia != nil && scenario.Nvidia.DriverVersion != "" {
		return scenario.Nvidia.DriverVersion
	}
	return defaultDriverVersion
}

func scenarioComputeCap(runtime *Runtime) string {
	if runtime.Scenario.Nvidia != nil && runtime.Scenario.Nvidia.ComputeCap != "" {
		return runtime.Scenario.Nvidia.ComputeCap
	}
	return defaultComputeCap
}

func scenarioCDIOutput(runtime *Runtime) string {
	if runtime.Scenario.Nvidia != nil && runtime.Scenario.Nvidia.CDIOutput != "" {
		return runtime.Scenario.Nvidia.CDIOutput
	}
	return defaultCDIOutput
}

func handleUname(runtime *Runtime, args []string, stdout io.Writer) int {
	machine, release := scenarioUname(runtime)
	mode := ""
	for _, arg := range args {
		switch arg {
		case "-r", "--kernel-release":
			mode = "r"
		case "-m", "--machine":
			mode = "m"
		}
	}
	if mode == "r" {
		fmt.Fprintln(stdout, release)
		return 0
	}
	fmt.Fprintln(stdout, machine)
	return 0
}

func handleModinfo(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	if runtime.Scenario.Driver != nil {
		return handleModinfoDriver(runtime, args, stdout, stderr)
	}
	version := scenarioDriverVersion(runtime)
	field := ""
	module := ""
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case arg == "-F" || arg == "--field":
			if index+1 >= len(args) {
				fmt.Fprintln(stderr, "modinfo: missing field")
				return 1
			}
			index++
			field = args[index]
		case strings.HasPrefix(arg, "--field="):
			field = strings.TrimPrefix(arg, "--field=")
		case arg == "-k" || arg == "--kernel":
			if index+1 < len(args) {
				index++
			}
		case strings.HasPrefix(arg, "--kernel="):
		case strings.HasPrefix(arg, "-"):
		default:
			module = arg
		}
	}
	if module != "nvidia" && module != "nvidia-uvm" {
		fmt.Fprintf(stderr, "modinfo: ERROR: Module %s not found.\n", module)
		return 1
	}
	if field == "" || field == "version" {
		fmt.Fprintln(stdout, version)
	}
	return 0
}

func handleLsmod(runtime *Runtime, stdout io.Writer) int {
	if runtime.Scenario.Driver != nil {
		return handleLsmodDriver(runtime, stdout)
	}
	modules := []string{"nvidia", "nvidia_uvm", "nvidia_modeset"}
	if runtime.Scenario.Nvidia != nil && len(runtime.Scenario.Nvidia.LoadedModules) > 0 {
		modules = runtime.Scenario.Nvidia.LoadedModules
	}
	fmt.Fprintln(stdout, "Module                  Size  Used by")
	for index, module := range modules {
		fmt.Fprintf(stdout, "%s              %d  0\n", module, 1000+index)
	}
	return 0
}

func handleCurl(runtime *Runtime, args []string, stdout io.Writer) int {
	url := ""
	for _, arg := range args {
		if strings.HasPrefix(arg, "http://") || strings.HasPrefix(arg, "https://") {
			url = arg
		}
	}
	if url == "" || runtime.Scenario.IMDS == nil {
		return 0
	}
	scenario := runtime.Scenario.IMDS
	switch {
	case strings.Contains(url, "/latest/api/token"):
		if scenario.Token != "" {
			fmt.Fprintln(stdout, scenario.Token)
		}
	case strings.Contains(url, "/latest/meta-data/public-ipv4"):
		if scenario.PublicIP != "" {
			fmt.Fprintln(stdout, scenario.PublicIP)
		}
	case strings.Contains(url, "/latest/meta-data/instance-type"):
		if scenario.InstanceType != "" {
			fmt.Fprintln(stdout, scenario.InstanceType)
		}
	}
	return 0
}

func handleHostnamectl(runtime *Runtime, args []string, stderr io.Writer) int {
	if len(args) >= 2 && args[0] == "set-hostname" {
		hostname := args[1]
		if err := runtime.UpdateState(func(state *State) error {
			state.Hostname = hostname
			return nil
		}, StateEvent{Kind: "hostnamectl", Key: "hostname", Value: hostname, Command: "hostnamectl"}); err != nil {
			fmt.Fprintf(stderr, "hostnamectl: %v\n", err)
			return 1
		}
	}
	return 0
}

func handleNvidiaSmi(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	if runtime.Scenario.Driver != nil {
		return handleNvidiaSmiDriver(runtime, args, stdout, stderr)
	}
	fields := []string{"driver_version"}
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case strings.HasPrefix(arg, "--query-gpu="):
			fields = strings.Split(strings.TrimPrefix(arg, "--query-gpu="), ",")
		case arg == "--query-gpu":
			if index+1 >= len(args) {
				fmt.Fprintln(stderr, "nvidia-smi: missing query fields")
				return 1
			}
			index++
			fields = strings.Split(args[index], ",")
		}
	}
	values := make([]string, 0, len(fields))
	for _, field := range fields {
		switch strings.TrimSpace(field) {
		case "driver_version":
			values = append(values, scenarioDriverVersion(runtime))
		case "compute_cap":
			values = append(values, scenarioComputeCap(runtime))
		default:
			values = append(values, "")
		}
	}
	fmt.Fprintln(stdout, strings.Join(values, ", "))
	return 0
}

func handleNvidiaCtk(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	output := ""
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case strings.HasPrefix(arg, "--output="):
			output = strings.TrimPrefix(arg, "--output=")
		case arg == "--output":
			if index+1 < len(args) {
				index++
				output = args[index]
			}
		}
	}
	if output == "" {
		return 0
	}
	target := remapRuntimeHostPath(runtime, output)
	if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
		fmt.Fprintf(stderr, "nvidia-ctk: %v\n", err)
		return 1
	}
	if err := os.WriteFile(target, []byte(scenarioCDIOutput(runtime)), 0o644); err != nil {
		fmt.Fprintf(stderr, "nvidia-ctk: %v\n", err)
		return 1
	}
	return 0
}

func handleTee(runtime *Runtime, args []string, stdin io.Reader, stdout io.Writer, stderr io.Writer) int {
	if runtime.Scenario.Driver != nil && runtime.Scenario.Driver.VersionlockTeeExitCode != 0 && len(args) > 0 {
		target := args[len(args)-1]
		if strings.Contains(target, "versionlock") {
			return runtime.Scenario.Driver.VersionlockTeeExitCode
		}
	}
	appendMode := false
	files := []string{}
	parsing := true
	for _, arg := range args {
		if parsing && arg == "--" {
			parsing = false
			continue
		}
		if parsing && strings.HasPrefix(arg, "-") && arg != "-" {
			switch {
			case arg == "-a" || arg == "--append":
				appendMode = true
			case arg == "-i" || arg == "--ignore-interrupts":
			case arg == "-p":
			case arg == "--output-error" || strings.HasPrefix(arg, "--output-error="):
			default:
				fmt.Fprintf(stderr, "tee: invalid option %q\n", arg)
				return 1
			}
			continue
		}
		files = append(files, arg)
	}
	flags := os.O_CREATE | os.O_WRONLY
	if appendMode {
		flags |= os.O_APPEND
	} else {
		flags |= os.O_TRUNC
	}
	writers := []io.Writer{stdout}
	var opened []*os.File
	exitCode := 0
	for _, path := range files {
		file, err := os.OpenFile(path, flags, 0o644)
		if err != nil {
			fmt.Fprintf(stderr, "tee: %s: %v\n", path, err)
			exitCode = 1
			continue
		}
		opened = append(opened, file)
		writers = append(writers, file)
	}
	if _, err := io.Copy(io.MultiWriter(writers...), stdin); err != nil {
		fmt.Fprintf(stderr, "tee: %v\n", err)
		exitCode = 1
	}
	for _, file := range opened {
		if err := file.Close(); err != nil {
			fmt.Fprintf(stderr, "tee: %v\n", err)
			exitCode = 1
		}
	}
	return exitCode
}

type ctrInvocation struct {
	namespace string
	group     string
	command   string
	rest      []string
}

func parseCtrInvocation(args []string) (ctrInvocation, error) {
	invocation := ctrInvocation{}
	index := 0
	for index < len(args) {
		arg := args[index]
		if arg == "--" {
			index++
			break
		}
		if !strings.HasPrefix(arg, "-") || arg == "-" {
			break
		}
		switch {
		case arg == "-n" || arg == "--namespace":
			if index+1 >= len(args) {
				return invocation, errors.New("ctr: missing namespace value")
			}
			invocation.namespace = args[index+1]
			index += 2
		case strings.HasPrefix(arg, "--namespace="):
			invocation.namespace = strings.TrimPrefix(arg, "--namespace=")
			index++
		case arg == "-a" || arg == "--address":
			if index+1 >= len(args) {
				return invocation, errors.New("ctr: missing address value")
			}
			index += 2
		case strings.HasPrefix(arg, "--address="):
			index++
		default:
			index++
		}
	}
	if index+2 > len(args) {
		return invocation, errors.New("ctr: missing subcommand")
	}
	invocation.group = args[index]
	invocation.command = args[index+1]
	invocation.rest = append([]string(nil), args[index+2:]...)
	return invocation, nil
}

func ctrOperands(args []string) []string {
	var operands []string
	skip := false
	for _, arg := range args {
		if skip {
			skip = false
			continue
		}
		if arg == "--" {
			continue
		}
		if strings.HasPrefix(arg, "-") && arg != "-" {
			switch arg {
			case "-a", "--address", "-n", "--namespace", "--platform":
				skip = true
			}
			continue
		}
		operands = append(operands, arg)
	}
	return operands
}

func handleCtr(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	invocation, err := parseCtrInvocation(args)
	if err != nil {
		fmt.Fprintln(stderr, err)
		return 1
	}
	if invocation.group != "i" && invocation.group != "images" && invocation.group != "image" {
		fmt.Fprintf(stderr, "ctr: unsupported command %q\n", invocation.group)
		return 1
	}
	switch invocation.command {
	case "import":
		return ctrImport(runtime, invocation, stderr)
	case "tag":
		return ctrTag(runtime, invocation, stderr)
	case "ls", "list":
		return ctrList(runtime, stdout, stderr)
	default:
		fmt.Fprintf(stderr, "ctr: unsupported %s command %q\n", invocation.group, invocation.command)
		return 1
	}
}

func ctrImport(runtime *Runtime, invocation ctrInvocation, stderr io.Writer) int {
	operands := ctrOperands(invocation.rest)
	if len(operands) == 0 {
		fmt.Fprintln(stderr, "ctr: import requires an archive path")
		return 1
	}
	name := strings.TrimSuffix(filepath.Base(operands[len(operands)-1]), ".tar")
	name = strings.TrimSuffix(name, "-container")
	if name == "" {
		fmt.Fprintln(stderr, "ctr: import archive name is empty")
		return 1
	}
	ref := "docker.io/library/" + name + ":latest"
	if scenario := runtime.Scenario.Ctr; scenario != nil {
		if override := scenario.ImportRefs[name]; override != "" {
			ref = override
		}
		for _, failImage := range scenario.FailImportImages {
			if failImage == name {
				fmt.Fprintf(stderr, "ctr: failed to import %s\n", name)
				return 1
			}
		}
		for _, blockedImage := range scenario.BlockImports {
			if blockedImage == name {
				if err := runtime.RecordStateEvent(StateEvent{Kind: "ctr_import_blocked", Key: name, Value: "import", Command: "ctr"}); err != nil {
					fmt.Fprintf(stderr, "ctr: %v\n", err)
					return 1
				}
				if err := waitForBlockRelease(runtime, "ctr", name); err != nil {
					fmt.Fprintf(stderr, "ctr: %v\n", err)
					return 1
				}
			}
		}
		if scenario.ImportBarrier > 0 {
			if code := ctrWaitImportBarrier(runtime, name, scenario.ImportBarrier, stderr); code != 0 {
				return code
			}
		}
	}
	if err := runtime.UpdateState(func(state *State) error {
		state.CtrImages = appendUnique(state.CtrImages, ref)
		return nil
	}, StateEvent{Kind: "ctr", Key: name, Value: "imported", Command: "ctr"}); err != nil {
		fmt.Fprintf(stderr, "ctr: %v\n", err)
		return 1
	}
	return 0
}

func ctrWaitImportBarrier(runtime *Runtime, name string, barrier int, stderr io.Writer) int {
	started := 0
	if err := runtime.UpdateState(func(state *State) error {
		state.CtrImportsStarted++
		started = state.CtrImportsStarted
		return nil
	}, StateEvent{Kind: "ctr_import_started", Key: name, Command: "ctr"}); err != nil {
		fmt.Fprintf(stderr, "ctr: %v\n", err)
		return 1
	}
	deadline := time.Now().Add(5 * time.Second)
	for started < barrier {
		if time.Now().After(deadline) {
			fmt.Fprintf(stderr, "ctr: import barrier timed out: %d of %d imports started\n", started, barrier)
			return 1
		}
		time.Sleep(10 * time.Millisecond)
		state, err := runtime.ReadState()
		if err != nil {
			fmt.Fprintf(stderr, "ctr: %v\n", err)
			return 1
		}
		started = state.CtrImportsStarted
	}
	return 0
}

func ctrTag(runtime *Runtime, invocation ctrInvocation, stderr io.Writer) int {
	operands := ctrOperands(invocation.rest)
	if len(operands) < 2 {
		fmt.Fprintln(stderr, "ctr: images tag requires source and destination")
		return 1
	}
	source := operands[len(operands)-2]
	destination := operands[len(operands)-1]
	state, err := runtime.ReadState()
	if err != nil {
		fmt.Fprintf(stderr, "ctr: %v\n", err)
		return 1
	}
	if !containsString(state.CtrImages, source) {
		fmt.Fprintf(stderr, "ctr: image %q not found\n", source)
		return 1
	}
	if err := runtime.UpdateState(func(state *State) error {
		state.CtrImages = appendUnique(state.CtrImages, destination)
		return nil
	}, StateEvent{Kind: "ctr", Key: destination, Value: "tagged", Command: "ctr"}); err != nil {
		fmt.Fprintf(stderr, "ctr: %v\n", err)
		return 1
	}
	return 0
}

func ctrList(runtime *Runtime, stdout io.Writer, stderr io.Writer) int {
	state, err := runtime.ReadState()
	if err != nil {
		fmt.Fprintf(stderr, "ctr: %v\n", err)
		return 1
	}
	for _, image := range state.CtrImages {
		fmt.Fprintln(stdout, image)
	}
	return 0
}

func appendUnique(values []string, value string) []string {
	if containsString(values, value) {
		return values
	}
	return append(values, value)
}

func containsString(values []string, value string) bool {
	for _, candidate := range values {
		if candidate == value {
			return true
		}
	}
	return false
}
