package deploytest

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
)

type driverRPM struct {
	Name     string
	Epoch    string
	Version  string
	Release  string
	Arch     string
	Path     string
	Unreadable bool
}

func (rpm driverRPM) nevra() string {
	base := rpm.Name + "-"
	if rpm.Epoch != "" {
		base += rpm.Epoch + ":"
	}
	base += rpm.Version
	if rpm.Release != "" {
		base += "-" + rpm.Release
	}
	if rpm.Arch != "" {
		base += "." + rpm.Arch
	}
	return base
}

func driverStateOf(runtime *Runtime) (DriverState, error) {
	state, err := runtime.ReadState()
	if err != nil {
		return DriverState{}, err
	}
	if state.Driver == nil {
		return *initialDriverState(runtime.Scenario), nil
	}
	return *state.Driver, nil
}

func updateDriverState(runtime *Runtime, kind string, key string, value string, command string, apply func(*DriverState)) error {
	return runtime.UpdateState(func(state *State) error {
		if state.Driver == nil {
			state.Driver = initialDriverState(runtime.Scenario)
		}
		apply(state.Driver)
		return nil
	}, StateEvent{Kind: kind, Key: key, Value: value, Command: command})
}

func driverScenario(runtime *Runtime) DriverScenario {
	if runtime.Scenario.Driver == nil {
		return DriverScenario{}
	}
	return *runtime.Scenario.Driver
}

func driverValue(value *string, fallback string) string {
	if value == nil {
		return fallback
	}
	return *value
}

func driverBool(value *bool, fallback bool) bool {
	if value == nil {
		return fallback
	}
	return *value
}

func driverKernel(runtime *Runtime) string {
	machine, release := scenarioUname(runtime)
	_ = machine
	return release
}

func driverMachine(runtime *Runtime) string {
	machine, _ := scenarioUname(runtime)
	return machine
}

func driverSysroot(runtime *Runtime) string {
	return runtime.Scenario.Sysroot
}

func driverSysrootPath(runtime *Runtime, hostPath string) string {
	root := driverSysroot(runtime)
	if root == "" || !filepath.IsAbs(hostPath) {
		return hostPath
	}
	return filepath.Join(root, strings.TrimPrefix(filepath.Clean(hostPath), "/"))
}

func driverEnsurePath(runtime *Runtime, hostPath string, dir bool) error {
	target := driverSysrootPath(runtime, hostPath)
	if dir {
		return os.MkdirAll(target, 0o755)
	}
	if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
		return err
	}
	file, err := os.OpenFile(target, os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	return file.Close()
}

var rpmFilenamePattern = regexp.MustCompile(`^(.+)-([0-9]+:)?([0-9][^-]*)-(.+?)\.([^.]+)$`)
var versionPattern = regexp.MustCompile(`([0-9]+(?:\.[0-9]+)+)`)

func parseRPMFilename(base string) driverRPM {
	trimmed := strings.TrimSuffix(base, ".rpm")
	if match := rpmFilenamePattern.FindStringSubmatch(trimmed); match != nil {
		return driverRPM{
			Name:    match[1],
			Epoch:   strings.TrimSuffix(match[2], ":"),
			Version: match[3],
			Release: match[4],
			Arch:    match[5],
		}
	}
	version := "620.70.06"
	if match := versionPattern.FindStringSubmatch(trimmed); match != nil {
		version = match[1]
	}
	return driverRPM{Name: "nvidia-open-" + version, Version: version}
}

func driverInstalledRPM(runtime *Runtime, state DriverState) driverRPM {
	machine := driverMachine(runtime)
	version := state.DriverVersion
	if version == "" {
		version = defaultDriverVersion
	}
	rpm := driverRPM{Name: "nvidia-open", Version: version, Release: "1.el9", Arch: machine, Epoch: "3"}
	if machine == "aarch64" {
		rpm = driverRPM{Name: "nvidia-open", Version: version, Release: "1.amzn2023", Arch: "noarch"}
	}
	if scenario := driverScenario(runtime); scenario.NEVRA != "" {
		parsed := parseRPMFilename(strings.TrimSuffix(scenario.NEVRA, ".rpm"))
		if parsed.Name != "" {
			rpm = parsed
		}
	}
	return rpm
}

func driverRPMHeaderOverride(scenario DriverScenario, rpm driverRPM, base string) (driverRPM, int) {
	override, ok := scenario.RPMHeaderOverrides[base]
	if !ok {
		return rpm, 0
	}
	if override.Name != nil {
		rpm.Name = *override.Name
	}
	if override.Version != nil {
		rpm.Version = *override.Version
	}
	if override.Release != nil {
		rpm.Release = *override.Release
	}
	if override.Arch != nil {
		rpm.Arch = *override.Arch
	}
	return rpm, override.ExitCode
}

func driverStagedRPM(runtime *Runtime, path string) (driverRPM, int, error) {
	scenario := driverScenario(runtime)
	if scenario.RPMUnreadable {
		return driverRPM{}, 1, errors.New("unreadable rpm")
	}
	if _, err := os.Stat(path); err != nil {
		return driverRPM{}, 1, err
	}
	base := filepath.Base(path)
	rpm := parseRPMFilename(base)
	rpm.Path = path
	rpm, rc := driverRPMHeaderOverride(scenario, rpm, base)
	if rc != 0 {
		return rpm, rc, errors.New("rpm header query failed")
	}
	return rpm, 0, nil
}

func replaceRPMFormat(format string, rpm driverRPM) string {
	replacer := strings.NewReplacer(
		"%{nevra}", rpm.nevra(),
		"%{NEVRA}", rpm.nevra(),
		"%{name}", rpm.Name,
		"%{NAME}", rpm.Name,
		"%{version}", rpm.Version,
		"%{VERSION}", rpm.Version,
		"%{release}", rpm.Release,
		"%{RELEASE}", rpm.Release,
		"%{arch}", rpm.Arch,
		"%{ARCH}", rpm.Arch,
		"%{epoch}", rpm.Epoch,
		"%{EPOCH}", rpm.Epoch,
	)
	return strings.ReplaceAll(replacer.Replace(format), `\n`, "\n")
}

func driverPayload(runtime *Runtime, rpm driverRPM, base string) []string {
	scenario := driverScenario(runtime)
	kernel := driverKernel(runtime)
	if rpm.Name == "nvidia-driver-selinux" || strings.HasPrefix(base, "nvidia-driver-selinux-") {
		if scenario.SelinuxPayloadHasDriver {
			return []string{
				"/lib/modules/" + kernel + "/kernel/drivers/video/nvidia.ko",
				"/usr/lib64/libnvidia-ml.so." + rpm.Version,
			}
		}
		return []string{
			"/usr/share/selinux/packages/nvidia-driver.pp.bz2",
			"/usr/share/licenses/nvidia-driver-selinux/LICENSE",
		}
	}
	if strings.HasPrefix(base, "kmod-nvidia-open-dkms-") || strings.HasPrefix(base, "nvidia-open-dkms-") {
		if scenario.DKMSPayload {
			if scenario.DKMSConfMissing {
				return nil
			}
			layout := scenario.DKMSSourceLayout
			if layout == "" {
				layout = "nvidia-open"
			}
			return []string{"/usr/src/" + layout + "-" + rpm.Version + "/dkms.conf"}
		}
		return []string{"/lib/modules/" + kernel + "/kernel/drivers/video/nvidia.ko"}
	}
	if strings.HasPrefix(base, "nvidia-open-") && !strings.HasPrefix(base, "nvidia-open-dkms-") {
		return []string{"/usr/lib/udev/rules.d/60-nvidia.rules"}
	}
	if scenario.PayloadMissingModule {
		return nil
	}
	return []string{"/lib/modules/" + kernel + "/kernel/drivers/video/nvidia.ko"}
}

func rpmsForState(runtime *Runtime, state DriverState) []driverRPM {
	var rpms []driverRPM
	if state.RPMInstalled {
		rpms = append(rpms, driverInstalledRPM(runtime, state))
	}
	if state.Variant == "dkms" && state.RPMInstalled {
		rpms = append(rpms, driverRPM{Name: "kmod-nvidia-open-dkms", Version: state.DriverVersion, Release: "1.el9", Arch: driverMachine(runtime)})
	}
	if state.RPMInstalled && state.Variant == "kmod" {
		rpms = append(rpms, driverRPM{Name: "kmod-nvidia-open", Version: state.DriverVersion, Release: "1.el9", Arch: driverMachine(runtime)})
	}
	if driverScenario(runtime).DKMSRPMPresent {
		rpms = append(rpms, driverRPM{Name: "nvidia-open-dkms", Version: state.DriverVersion, Release: "1.el9", Arch: "noarch"})
	}
	return rpms
}

func findInstalledRPM(rpms []driverRPM, query string) (driverRPM, bool) {
	query = strings.TrimSuffix(query, ".x86_64")
	query = strings.TrimSuffix(query, ".aarch64")
	query = strings.TrimSuffix(query, ".noarch")
	for _, rpm := range rpms {
		if rpm.Name == query {
			return rpm, true
		}
	}
	return driverRPM{}, false
}

func handleRPM(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	state, err := driverStateOf(runtime)
	if err != nil {
		fmt.Fprintf(stderr, "rpm: %v\n", err)
		return 1
	}
	for _, arg := range args {
		if arg == "--import" {
			if scenario.DNFKeyMissing {
				return 1
			}
			return 0
		}
	}
	fileQuery := false
	query := false
	packageQuery := false
	listPayload := false
	verify := false
	qf := ""
	formatPending := false
	var pkgs []string
	for _, arg := range args {
		if formatPending {
			qf = arg
			formatPending = false
			continue
		}
		switch {
		case arg == "--qf" || arg == "--queryformat":
			formatPending = true
		case strings.HasPrefix(arg, "--qf="):
			qf = strings.TrimPrefix(arg, "--qf=")
		case strings.HasPrefix(arg, "--queryformat="):
			qf = strings.TrimPrefix(arg, "--queryformat=")
		case arg == "-qf":
			fileQuery = true
			query = true
		case arg == "-q" || arg == "--query":
			query = true
		case arg == "-qp" || arg == "-qpl" || strings.Contains(arg, "p") && strings.HasPrefix(arg, "-"):
			packageQuery = true
			query = true
			if strings.Contains(arg, "l") {
				listPayload = true
			}
		case arg == "-qlp":
			packageQuery = true
			query = true
			listPayload = true
		case arg == "-K" || arg == "--checksig":
			verify = true
		case arg == "-f" || arg == "--file":
			fileQuery = true
		case strings.HasPrefix(arg, "-"):
		default:
			pkgs = append(pkgs, arg)
		}
	}
	if strings.Contains(strings.Join(args, " "), "-qlp") {
		packageQuery = true
		query = true
		listPayload = true
	}
	if strings.Contains(strings.Join(args, " "), "-qp") {
		packageQuery = true
		query = true
	}
	if verify {
		if scenario.DNFKeyMissing {
			return 1
		}
		for _, pkg := range pkgs {
			if scenario.RPMUnreadable {
				return 1
			}
			if _, err := os.Stat(pkg); err != nil {
				return 1
			}
		}
		return 0
	}
	if listPayload {
		if len(pkgs) == 0 {
			return 1
		}
		rpm, rc, err := driverStagedRPM(runtime, pkgs[len(pkgs)-1])
		if err != nil {
			return rc
		}
		for _, line := range driverPayload(runtime, rpm, filepath.Base(pkgs[len(pkgs)-1])) {
			fmt.Fprintln(stdout, line)
		}
		return 0
	}
	if packageQuery {
		if len(pkgs) == 0 {
			return 1
		}
		rpm, rc, err := driverStagedRPM(runtime, pkgs[len(pkgs)-1])
		if err != nil {
			return rc
		}
		if qf != "" {
			fmt.Fprint(stdout, replaceRPMFormat(qf, rpm))
		} else {
			fmt.Fprintf(stdout, "nvidia-open-%s\n", rpm.Version)
		}
		return 0
	}
	if fileQuery {
		if len(pkgs) == 0 {
			return 1
		}
		file := pkgs[len(pkgs)-1]
		owner := ""
		switch {
		case strings.Contains(file, "fabricmanager"):
			owner = scenario.UnitOwnerFabricmanager
		case strings.Contains(file, "persistenced"):
			owner = scenario.UnitOwnerPersistenced
		}
		if owner == "" {
			fmt.Fprintf(stderr, "error: file %s is not owned by any package\n", file)
			return 1
		}
		if strings.Contains(qf, "%{NAME}") || strings.Contains(qf, "%{name}") {
			name := owner
			if index := strings.Index(name, "-"); index > 0 {
				if match := versionPattern.FindStringIndex(name); match != nil && match[0] > 0 {
					name = strings.TrimRight(name[:match[0]], "-")
				}
			}
			fmt.Fprintln(stdout, name)
		} else {
			fmt.Fprintln(stdout, owner)
		}
		return 0
	}
	if query {
		if len(pkgs) == 0 {
			return 1
		}
		pkg := pkgs[len(pkgs)-1]
		if strings.HasPrefix(pkg, "kmod-nvidia-open-dkms") {
			if state.Variant == "dkms" && state.RPMInstalled {
				return 0
			}
			return 1
		}
		if strings.HasPrefix(pkg, "nvidia-open-dkms") {
			if scenario.DKMSRPMPresent {
				return 0
			}
			return 1
		}
		if strings.HasPrefix(pkg, "kmod-nvidia-open") {
			if state.Variant == "kmod" && state.RPMInstalled {
				return 0
			}
			return 1
		}
		if strings.Contains(pkg, "kernel6.12-devel-") || strings.Contains(pkg, "kernel-devel-") {
			prefix := state.KernelPrereqPrefix
			want := "kernel"
			if strings.Contains(pkg, "kernel6.12-devel-") {
				want = "kernel6.12"
			}
			if prefix == want && state.KernelDevel {
				return 0
			}
			return 1
		}
		if strings.Contains(pkg, "kernel6.12-headers-") || strings.Contains(pkg, "kernel-headers-") {
			prefix := state.KernelPrereqPrefix
			want := "kernel"
			if strings.Contains(pkg, "kernel6.12-headers-") {
				want = "kernel6.12"
			}
			if prefix == want && state.KernelHeaders {
				return 0
			}
			return 1
		}
		if pkg == "nvidia-open" || strings.HasPrefix(pkg, "nvidia-open.") {
			if !state.RPMInstalled {
				fmt.Fprintf(stderr, "package %s is not installed\n", pkg)
				return 1
			}
			rpm := driverInstalledRPM(runtime, state)
			if qf != "" {
				fmt.Fprint(stdout, replaceRPMFormat(qf, rpm))
			} else if strings.Contains(strings.Join(args, " "), "%{VERSION}") {
				fmt.Fprintln(stdout, rpm.Version)
			} else {
				fmt.Fprintln(stdout, rpm.nevra())
			}
			return 0
		}
		fmt.Fprintf(stderr, "package %s is not installed\n", pkg)
		return 1
	}
	return 0
}

func handleModinfoDriver(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	if scenario.ModinfoMissing {
		return 1
	}
	if scenario.ModinfoRequiresRoot && os.Getenv("DEPLOYTEST_SUDO_ACTIVE") != "1" {
		return 1
	}
	state, err := driverStateOf(runtime)
	if err != nil {
		return 1
	}
	if !state.RPMInstalled && !state.RunManaged {
		return 1
	}
	version := state.DriverVersion
	if version == "" {
		return 1
	}
	filename := false
	field := ""
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case arg == "-n" || arg == "--filename":
			filename = true
		case arg == "-F" || arg == "--field":
			if index+1 < len(args) {
				index++
				field = args[index]
			}
		case strings.HasPrefix(arg, "--field="):
			field = strings.TrimPrefix(arg, "--field=")
		case arg == "-k" || arg == "--kernel":
			if index+1 < len(args) {
				index++
			}
		}
	}
	if filename {
		kernel := driverKernel(runtime)
		hostPath := "/lib/modules/" + kernel + "/kernel/drivers/video/nvidia.ko"
		if err := driverEnsurePath(runtime, hostPath, false); err != nil {
			return 1
		}
		fmt.Fprintln(stdout, driverSysrootPath(runtime, hostPath))
		return 0
	}
	module := "nvidia"
	for _, arg := range args {
		if !strings.HasPrefix(arg, "-") && arg != field {
			module = arg
		}
	}
	if module == "nvidia-uvm" && state.UVMStale {
		if scenario.UVMVersionOverride != "" {
			fmt.Fprintln(stdout, scenario.UVMVersionOverride)
			return 0
		}
		if scenario.StaleUVMVersion != "" {
			fmt.Fprintln(stdout, scenario.StaleUVMVersion)
			return 0
		}
	}
	fmt.Fprintln(stdout, version)
	return 0
}

func handleLsmodDriver(runtime *Runtime, stdout io.Writer) int {
	state, err := driverStateOf(runtime)
	if err != nil {
		return 1
	}
	fmt.Fprintln(stdout, "Module                  Size  Used by")
	modules := append([]string(nil), state.Modules...)
	var builder strings.Builder
	for index, module := range modules {
		fmt.Fprintf(&builder, "%-20s %d  0\n", module, 123+index)
	}
	fmt.Fprint(stdout, builder.String())
	return 0
}

func handleNvidiaSmiDriver(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	if scenario.SmiExitCode != 0 {
		return scenario.SmiExitCode
	}
	state, err := driverStateOf(runtime)
	if err != nil {
		return 1
	}
	version := state.DriverVersion
	if version == "" {
		return 1
	}
	fields := []string{}
	for index := 0; index < len(args); index++ {
		arg := args[index]
		switch {
		case strings.HasPrefix(arg, "--query-gpu="):
			fields = append(fields, strings.Split(strings.TrimPrefix(arg, "--query-gpu="), ",")...)
		case arg == "--query-gpu":
			if index+1 < len(args) {
				index++
				fields = append(fields, strings.Split(args[index], ",")...)
			}
		}
	}
	if len(fields) == 0 {
		fmt.Fprintf(stdout, "Fake NVIDIA-SMI\nDriver Version: %s\n", version)
		return 0
	}
	values := make([]string, 0, len(fields))
	for _, field := range fields {
		switch strings.TrimSpace(field) {
		case "driver_version":
			values = append(values, version)
		case "compute_cap":
			values = append(values, scenarioComputeCap(runtime))
		default:
			values = append(values, "")
		}
	}
	fmt.Fprintln(stdout, strings.Join(values, ", "))
	return 0
}

func handleNvidiaUninstall(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	return driverScenario(runtime).UninstallExitCode
}

func parseModprobe(args []string) (bool, string) {
	remove := false
	module := ""
	for _, arg := range args {
		switch {
		case arg == "-r" || arg == "--remove":
			remove = true
		case strings.HasPrefix(arg, "-"):
		default:
			if module == "" {
				module = arg
			}
		}
	}
	return remove, module
}

func driverProcVersionPath() string {
	return os.Getenv("NVIDIA_PROC_VERSION_FILE")
}

func handleModprobe(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	remove, module := parseModprobe(args)
	stuck := scenario.ProcVersionStuck
	if remove {
		if scenario.RmmodBusy {
			return 1
		}
		if err := updateDriverState(runtime, "modprobe", module, "removed", "modprobe", func(state *DriverState) {
			next := state.Modules[:0]
			for _, current := range state.Modules {
				if current != module {
					next = append(next, current)
				}
			}
			state.Modules = next
		}); err != nil {
			return 1
		}
		if module == "nvidia" && !stuck {
			if path := driverProcVersionPath(); path != "" {
				_ = os.Remove(path)
			}
		}
		if scenario.ModprobeRemovePartial != "" && module == scenario.ModprobeRemovePartial {
			return 1
		}
		return 0
	}
	if scenario.ModprobeExitCode != 0 {
		return scenario.ModprobeExitCode
	}
	if err := updateDriverState(runtime, "modprobe", module, "loaded", "modprobe", func(state *DriverState) {
		for _, current := range state.Modules {
			if current == module {
				return
			}
		}
		state.Modules = append(state.Modules, module)
	}); err != nil {
		return 1
	}
	if module == "nvidia" && !stuck {
		if path := driverProcVersionPath(); path != "" {
			state, err := driverStateOf(runtime)
			if err == nil && state.DriverVersion != "" {
				content := fmt.Sprintf("NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  %s  Release Build\n", state.DriverVersion)
				if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
					fmt.Fprintf(stderr, "modprobe: %v\n", err)
				}
			}
		}
	}
	return 0
}

func handleRmmod(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	if scenario.RmmodBusy {
		return 1
	}
	state, err := driverStateOf(runtime)
	if err != nil {
		return 1
	}
	loaded := map[string]bool{}
	for _, module := range state.Modules {
		loaded[module] = true
	}
	for _, module := range args {
		if strings.HasPrefix(module, "-") {
			continue
		}
		if !loaded[module] {
			return 1
		}
		delete(loaded, module)
		if module == "nvidia" && !scenario.ProcVersionStuck {
			if path := driverProcVersionPath(); path != "" {
				_ = os.Remove(path)
			}
		}
	}
	modules := make([]string, 0, len(loaded))
	for _, module := range state.Modules {
		if loaded[module] {
			modules = append(modules, module)
		}
	}
	if err := updateDriverState(runtime, "rmmod", strings.Join(args, " "), "removed", "rmmod", func(driver *DriverState) {
		driver.Modules = modules
	}); err != nil {
		return 1
	}
	return 0
}

func handleDepmod(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	return driverScenario(runtime).DepmodExitCode
}

func handleFuser(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	if driverScenario(runtime).Holder {
		return 0
	}
	return 1
}

func parseDNF(args []string) (subcmd string, positionals []string, destdir string, allowerasing bool, downloadonly bool, qf string, arch string) {
	pending := ""
	for index := 0; index < len(args); index++ {
		arg := args[index]
		if pending != "" {
			switch pending {
			case "destdir":
				destdir = arg
			case "qf", "queryformat":
				qf = arg
			case "arch":
				arch = arg
			}
			pending = ""
			continue
		}
		switch {
		case arg == "--destdir":
			pending = "destdir"
		case strings.HasPrefix(arg, "--destdir="):
			destdir = strings.TrimPrefix(arg, "--destdir=")
		case arg == "--qf" || arg == "--queryformat":
			pending = "qf"
		case strings.HasPrefix(arg, "--qf="):
			qf = strings.TrimPrefix(arg, "--qf=")
		case strings.HasPrefix(arg, "--queryformat="):
			qf = strings.TrimPrefix(arg, "--queryformat=")
		case arg == "--arch":
			pending = "arch"
		case strings.HasPrefix(arg, "--arch="):
			arch = strings.TrimPrefix(arg, "--arch=")
		case arg == "--downloadonly":
			downloadonly = true
		case arg == "--allowerasing":
			allowerasing = true
		case strings.HasPrefix(arg, "-"):
		default:
			if subcmd == "" {
				subcmd = arg
			} else {
				positionals = append(positionals, arg)
			}
		}
	}
	return
}

func dnfTokenAvailable(runtime *Runtime, token string) bool {
	scenario := driverScenario(runtime)
	switch {
	case token == "nvidia-open" || strings.HasPrefix(token, "nvidia-open-"):
		return driverBool(scenario.PackageAvailable, true)
	case token == "nvidia-fabricmanager" || strings.HasPrefix(token, "nvidia-fabricmanager-"):
		return scenario.RepoqueryFabricmanager != ""
	case token == "nvidia-persistenced" || strings.HasPrefix(token, "nvidia-persistenced-"):
		return scenario.RepoqueryPersistenced != ""
	}
	return true
}

func dnfWriteClosure(runtime *Runtime, destdir string, state DriverState, positionals []string) error {
	scenario := driverScenario(runtime)
	if destdir == "" {
		return errors.New("missing destdir")
	}
	if scenario.DNFEmpty {
		return nil
	}
	if err := os.MkdirAll(destdir, 0o755); err != nil {
		return err
	}
	arch := driverMachine(runtime)
	kernel := driverKernel(runtime)
	version := defaultDriverVersion
	variant := state.Variant
	if variant == "" {
		variant = "kmod"
	}
	files := []string{}
	if arch == "aarch64" {
		files = append(files, "nvidia-open-"+version+"-1.amzn2023.noarch.rpm")
		files = append(files, "nvidia-driver-cuda-"+version+"-1.amzn2023.aarch64.rpm")
		files = append(files, "nvidia-kmod-common-"+version+"-1.amzn2023.noarch.rpm")
		files = append(files, "kmod-nvidia-open-dkms-"+version+"-1.amzn2023.aarch64.rpm")
	} else {
		files = append(files, "nvidia-open-3:"+version+"-1.el9.x86_64.rpm")
		if scenario.DNFClosureIncomplete {
			return writeZeroRPMs(destdir, files)
		}
		if scenario.StageIncludeSelinux {
			files = append(files, "nvidia-driver-selinux-0.1-3.el9.noarch.rpm")
		}
		files = append(files, "nvidia-driver-"+version+"-1.el9.x86_64.rpm")
		files = append(files, "nvidia-driver-cuda-"+version+"-1.el9.x86_64.rpm")
		files = append(files, "nvidia-kmod-common-"+version+"-1.el9.x86_64.rpm")
		if variant == "dkms" {
			files = append(files, "kmod-nvidia-open-dkms-"+version+"-1.el9.x86_64.rpm")
		} else {
			files = append(files, "kmod-nvidia-open-"+version+"-1.el9.x86_64.rpm")
		}
		if scenario.StageIncludeDKMS || scenario.StageIncludeBuildPrereqs {
			files = append(files, "dkms-3.0.0-1.el9.noarch.rpm")
		}
		if scenario.StageIncludeBuildPrereqs {
			files = append(files, "kernel-devel-"+kernel+".x86_64.rpm")
			files = append(files, "kernel-headers-"+kernel+".x86_64.rpm")
		}
		if scenario.StageIncludeKernelPrereqs && !hasKernelPrereqToken(positionals) {
			prefix := state.KernelPrereqPrefix
			if prefix == "" {
				prefix = "kernel"
			}
			files = append(files, prefix+"-devel-"+kernel+".x86_64.rpm")
			files = append(files, prefix+"-headers-"+kernel+".x86_64.rpm")
		}
	}
	return writeZeroRPMs(destdir, files)
}

func hasKernelPrereqToken(tokens []string) bool {
	for _, token := range tokens {
		if strings.Contains(token, "kernel") && (strings.Contains(token, "-devel-") || strings.Contains(token, "-headers-")) {
			return true
		}
	}
	return false
}

func writeZeroRPMs(destdir string, names []string) error {
	for _, name := range names {
		path := filepath.Join(destdir, name)
		file, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY, 0o644)
		if err != nil {
			return err
		}
		if err := file.Close(); err != nil {
			return err
		}
	}
	return nil
}

func handleDNF(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	state, err := driverStateOf(runtime)
	if err != nil {
		return 1
	}
	subcmd, positionals, destdir, allowerasing, downloadonly, qf, arch := parseDNF(args)
	switch subcmd {
	case "config-manager":
		return 0
	case "list":
		if !driverBool(scenario.PackageAvailable, true) {
			return 1
		}
		return 0
	case "install":
		if downloadonly {
			if destdir == "" {
				return 1
			}
			for _, token := range positionals {
				if !dnfTokenAvailable(runtime, token) {
					fmt.Fprintf(stderr, "No match for argument: %s\n", token)
					return 1
				}
				if scenario.OptionalDownloadExitCode != 0 && (strings.HasPrefix(token, "nvidia-fabricmanager") || strings.HasPrefix(token, "nvidia-persistenced")) {
					fmt.Fprintf(stderr, "fake dnf: optional download failed: %s\n", token)
					return scenario.OptionalDownloadExitCode
				}
			}
			if scenario.DNFDownloadOnlyExitCode != 0 {
				if scenario.DNFStageStderr != "" {
					fmt.Fprintln(stderr, scenario.DNFStageStderr)
				}
				return scenario.DNFDownloadOnlyExitCode
			}
			if err := dnfWriteClosure(runtime, destdir, state, positionals); err != nil {
				fmt.Fprintf(stderr, "dnf: %v\n", err)
				return 1
			}
			for _, token := range positionals {
				if strings.Contains(token, "kernel") && (strings.Contains(token, "-devel-") || strings.Contains(token, "-headers-")) {
					base := filepath.Base(token)
					if !strings.HasSuffix(base, ".rpm") {
						base += "." + driverMachine(runtime) + ".rpm"
					}
					file, err := os.OpenFile(filepath.Join(destdir, base), os.O_CREATE|os.O_WRONLY, 0o644)
					if err == nil {
						_ = file.Close()
					}
				}
			}
			if scenario.DNFDownloadOnlyChmod != "" {
				if mode, err := strconv.ParseUint(scenario.DNFDownloadOnlyChmod, 8, 32); err == nil {
					_ = os.Chmod(destdir, os.FileMode(mode))
				}
			}
			if scenario.DNFStageStderr != "" {
				fmt.Fprintln(stderr, scenario.DNFStageStderr)
			}
			return 0
		}
		if scenario.DNFExitCode != 0 {
			return scenario.DNFExitCode
		}
		driverInstall := allowerasing
		installedDKMS := false
		installedKernelDevel := false
		installedKernelHeaders := false
		installedVariant := ""
		for _, token := range positionals {
			base := filepath.Base(token)
			switch {
			case strings.HasPrefix(base, "dkms-") && strings.HasSuffix(base, ".rpm"):
				installedDKMS = true
			case strings.Contains(base, "kernel") && strings.Contains(base, "-devel-") && strings.HasSuffix(base, ".rpm"):
				installedKernelDevel = true
			case strings.Contains(base, "kernel") && strings.Contains(base, "-headers-") && strings.HasSuffix(base, ".rpm"):
				installedKernelHeaders = true
			case strings.HasPrefix(base, "kmod-nvidia-open-dkms-"):
				driverInstall = true
				installedVariant = "dkms"
			case strings.HasPrefix(base, "kmod-nvidia-open-"):
				driverInstall = true
				installedVariant = "kmod"
			case strings.HasPrefix(base, "nvidia-open-") && !strings.HasPrefix(base, "nvidia-open-dkms-"):
				driverInstall = true
			}
		}
		if installedDKMS {
			if err := driverEnsureDKMSBinary(runtime); err != nil {
				fmt.Fprintf(stderr, "dnf: %v\n", err)
			}
			_ = updateDriverState(runtime, "dnf", "dkms", "installed", "dnf", func(driver *DriverState) {
				driver.DKMSToolPresent = true
			})
		}
		if installedKernelDevel {
			_ = driverEnsurePath(runtime, "/usr/src/kernels/"+driverKernel(runtime)+"/Makefile", false)
			_ = updateDriverState(runtime, "dnf", "kernel-devel", "installed", "dnf", func(driver *DriverState) {
				driver.KernelDevel = true
			})
		}
		if installedKernelHeaders {
			_ = driverEnsurePath(runtime, "/lib/modules/"+driverKernel(runtime)+"/build", true)
			_ = updateDriverState(runtime, "dnf", "kernel-headers", "installed", "dnf", func(driver *DriverState) {
				driver.KernelHeaders = true
			})
		}
		if driverInstall && driverBool(scenario.DNFUpgradesDriver, true) {
			if installedVariant == "" {
				if state.Variant == "dkms" {
					installedVariant = "dkms"
				} else {
					installedVariant = "kmod"
				}
			}
			_ = updateDriverState(runtime, "dnf", "driver", "installed", "dnf", func(driver *DriverState) {
				driver.DriverVersion = defaultDriverVersion
				driver.Variant = installedVariant
				driver.RPMInstalled = true
				driver.RunManaged = false
				if scenario.UVMVersionOverride == "" {
					driver.UVMStale = false
				}
				if scenario.DNFDKMSInstallRegisters && installedVariant == "dkms" {
					identity := driver.DKMSInstallIdentity
					if identity == "" {
						identity = "nvidia-open/" + defaultDriverVersion
					}
					driver.DKMSInstallRegistered = identity
				}
			})
		}
		return 0
	case "repoquery":
		if scenario.RepoqueryExitCode != 0 {
			return scenario.RepoqueryExitCode
		}
		for _, token := range positionals {
			name := ""
			rows := ""
			switch {
			case strings.Contains(token, "fabricmanager"):
				name = "nvidia-fabricmanager"
				rows = scenario.RepoqueryFabricmanager
			case strings.Contains(token, "persistenced"):
				name = "nvidia-persistenced"
				rows = scenario.RepoqueryPersistenced
			case strings.Contains(token, "kernel6.12-devel-"):
				name = "kernel6.12-devel"
				rows = scenario.RepoqueryKernel612Devel
			case strings.Contains(token, "kernel6.12-headers-"):
				name = "kernel6.12-headers"
				rows = scenario.RepoqueryKernel612Headers
			case strings.Contains(token, "kernel-devel-"):
				name = "kernel-devel"
				rows = scenario.RepoqueryKernelDevel
			case strings.Contains(token, "kernel-headers-"):
				name = "kernel-headers"
				rows = scenario.RepoqueryKernelHeaders
			default:
				continue
			}
			if rows == "" {
				continue
			}
			queryArch := arch
			if queryArch == "" {
				queryArch = driverMachine(runtime)
			}
			for _, line := range strings.Split(rows, "\n") {
				line = strings.TrimSpace(line)
				if line == "" {
					continue
				}
				version := line
				release := ""
				if index := strings.Index(line, "-"); index > 0 {
					version = line[:index]
					release = line[index+1:]
				}
				if qf != "" {
					out := qf
					out = strings.ReplaceAll(out, "%{name}", name)
					out = strings.ReplaceAll(out, "%{version}-%{release}", line)
					out = strings.ReplaceAll(out, "%{version}", version)
					out = strings.ReplaceAll(out, "%{release}", release)
					out = strings.ReplaceAll(out, "%{arch}", queryArch)
					out = strings.ReplaceAll(out, `\n`, "\n")
					fmt.Fprint(stdout, out)
				} else {
					fmt.Fprintf(stdout, "%s %s %s\n", name, line, queryArch)
				}
			}
		}
		return 0
	}
	return 0
}

func driverEnsureDKMSBinary(runtime *Runtime) error {
	pathEnv := filepath.SplitList(os.Getenv("PATH"))
	fakeDir := ""
	for _, dir := range pathEnv {
		if _, err := os.Stat(filepath.Join(dir, "rpm")); err == nil {
			fakeDir = dir
			break
		}
	}
	if fakeDir == "" {
		return errors.New("fake command directory not found")
	}
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	target := filepath.Join(fakeDir, "dkms")
	if _, err := os.Lstat(target); err == nil {
		return nil
	}
	return os.Symlink(exe, target)
}

func driverConfValue(conf string, key string) (string, bool) {
	file, err := os.Open(conf)
	if err != nil {
		return "", false
	}
	defer file.Close()
	scanner := bufio.NewScanner(file)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		line = strings.TrimPrefix(line, "export ")
		if !strings.HasPrefix(line, key+"=") {
			continue
		}
		value := strings.TrimPrefix(line, key+"=")
		value = strings.Trim(value, "\"'")
		if value == "" {
			return "", false
		}
		return value, true
	}
	return "", false
}

func driverDKMSSource(runtime *Runtime, module string, version string) string {
	root := os.Getenv("NVIDIA_DKMS_SRC_ROOT")
	if root == "" {
		root = "/usr/src"
	}
	return filepath.Join(root, module+"-"+version)
}

func driverDKMSArgs(args []string) string {
	for _, arg := range args {
		if strings.HasPrefix(arg, "-") {
			continue
		}
		if strings.Contains(arg, "/") {
			return arg
		}
	}
	return ""
}

func handleDKMS(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	if len(args) == 0 {
		return scenario.DKMSExitCode
	}
	switch args[0] {
	case "status":
		if scenario.DKMSStatus != "" {
			fmt.Fprintln(stdout, scenario.DKMSStatus)
		}
		state, err := driverStateOf(runtime)
		if err == nil && state.DKMSInstallRegistered != "" {
			if !strings.Contains(scenario.DKMSStatus, state.DKMSInstallRegistered) {
				fmt.Fprintf(stdout, "%s, %s, %s: installed\n", state.DKMSInstallRegistered, driverKernel(runtime), driverMachine(runtime))
			}
		}
		if scenario.DKMSStatusExitCode != 0 {
			return scenario.DKMSStatusExitCode
		}
		return scenario.DKMSExitCode
	case "remove":
		if scenario.DKMSRemoveExitCode != 0 {
			return scenario.DKMSRemoveExitCode
		}
		return scenario.DKMSExitCode
	case "add":
		token := driverDKMSArgs(args)
		if token == "" {
			return 1
		}
		parts := strings.SplitN(token, "/", 2)
		if len(parts) != 2 {
			return 1
		}
		src := driverDKMSSource(runtime, parts[0], parts[1])
		conf := filepath.Join(src, "dkms.conf")
		if _, err := os.Stat(conf); err != nil {
			return 1
		}
		if name, ok := driverConfValue(conf, "PACKAGE_NAME"); ok && name != parts[0] {
			fmt.Fprintf(stderr, "Error! dkms.conf PACKAGE_NAME=%s does not match %s\n", name, parts[0])
			return 1
		}
		if version, ok := driverConfValue(conf, "PACKAGE_VERSION"); ok && version != parts[1] {
			fmt.Fprintf(stderr, "Error! dkms.conf PACKAGE_VERSION=%s does not match %s\n", version, parts[1])
			return 1
		}
		if err := updateDriverState(runtime, "dkms", token, "added", "dkms", func(driver *DriverState) {
			driver.DKMSRegistered = appendUnique(driver.DKMSRegistered, token)
		}); err != nil {
			return 1
		}
		if !scenario.DKMSAddQuiet {
			libRoot := os.Getenv("NVIDIA_DKMS_LIB_ROOT")
			if libRoot == "" {
				libRoot = "/var/lib/dkms"
			}
			fmt.Fprintf(stdout, "Creating symlink %s/%s/%s/source -> %s\n", libRoot, parts[0], parts[1], src)
		}
		return 0
	case "build", "install":
		token := driverDKMSArgs(args)
		if token == "" {
			return 1
		}
		parts := strings.SplitN(token, "/", 2)
		if len(parts) != 2 {
			return 1
		}
		src := driverDKMSSource(runtime, parts[0], parts[1])
		conf := filepath.Join(src, "dkms.conf")
		if _, err := os.Stat(conf); err != nil {
			fmt.Fprintf(stderr, "Error! Could not find module source directory for %s\n", token)
			return 1
		}
		state, err := driverStateOf(runtime)
		if err != nil {
			return 1
		}
		registered := false
		for _, current := range state.DKMSRegistered {
			if current == token {
				registered = true
			}
		}
		if strings.Contains(scenario.DKMSStatus, token) {
			registered = true
		}
		if !registered {
			fmt.Fprintf(stderr, "Error! Could not find module source directory for %s\n", token)
			return 1
		}
		if name, ok := driverConfValue(conf, "PACKAGE_NAME"); ok && name != parts[0] {
			fmt.Fprintf(stderr, "Error! dkms.conf PACKAGE_NAME=%s does not match %s\n", name, parts[0])
			return 1
		}
		if version, ok := driverConfValue(conf, "PACKAGE_VERSION"); ok && version != parts[1] {
			fmt.Fprintf(stderr, "Error! dkms.conf PACKAGE_VERSION=%s does not match %s\n", version, parts[1])
			return 1
		}
		if scenario.DKMSMakeLog != "" {
			libRoot := os.Getenv("NVIDIA_DKMS_LIB_ROOT")
			if libRoot == "" {
				libRoot = "/var/lib/dkms"
			}
			makeDir := filepath.Join(libRoot, parts[0], parts[1], "build")
			_ = os.MkdirAll(makeDir, 0o755)
			_ = os.WriteFile(filepath.Join(makeDir, "make.log"), []byte(scenario.DKMSMakeLog+"\n"), 0o644)
		}
		if scenario.DKMSBuildExitCode != 0 {
			if scenario.DKMSBuildStdout != "" {
				fmt.Fprintln(stdout, scenario.DKMSBuildStdout)
			}
			message := scenario.DKMSBuildStderr
			if message == "" {
				message = "Error! Build of " + parts[0] + ".ko failed for " + parts[1]
			}
			fmt.Fprintln(stderr, message)
			return scenario.DKMSBuildExitCode
		}
		return 0
	}
	return scenario.DKMSExitCode
}

func handleRpm2Cpio(runtime *Runtime, args []string, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	if len(args) == 0 {
		return 1
	}
	path := args[len(args)-1]
	base := filepath.Base(path)
	if !strings.HasPrefix(base, "kmod-nvidia-open-dkms-") && !strings.HasPrefix(base, "nvidia-open-dkms-") {
		return 1
	}
	if scenario.RPMUnreadable {
		return 1
	}
	if _, err := os.Stat(path); err != nil {
		return 1
	}
	layout := scenario.DKMSSourceLayout
	if layout == "" {
		layout = "nvidia-open"
	}
	version := defaultDriverVersion
	if match := versionPattern.FindStringSubmatch(base); match != nil {
		version = match[1]
	}
	for _, line := range []string{
		"/usr/src/" + layout + "-" + version + "/dkms.conf",
		"/usr/src/" + layout + "-" + version + "/kernel-open/dkms.conf",
		"/usr/src/" + layout + "-" + version + "/nvidia-open.mod.c",
	} {
		fmt.Fprintln(stdout, line)
	}
	return 0
}

func handleCpio(runtime *Runtime, args []string, stdin io.Reader, stdout io.Writer, stderr io.Writer) int {
	scenario := driverScenario(runtime)
	cwd, err := os.Getwd()
	if err != nil {
		return 1
	}
	layout := scenario.DKMSSourceLayout
	if layout == "" {
		layout = "nvidia-open"
	}
	pkgName := scenario.DKMSPackageName
	if pkgName == nil {
		value := layout
		pkgName = &value
	}
	pkgVersion := scenario.DKMSPackageVersion
	if pkgVersion == nil {
		value := defaultDriverVersion
		pkgVersion = &value
	}
	scanner := bufio.NewScanner(stdin)
	wrote := false
	for scanner.Scan() {
		path := strings.TrimSpace(scanner.Text())
		if path == "" {
			continue
		}
		rel := strings.TrimPrefix(path, "/")
		target := filepath.Join(cwd, filepath.FromSlash(rel))
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			fmt.Fprintf(stderr, "cpio: %v\n", err)
			return 1
		}
		if strings.HasSuffix(rel, "/dkms.conf") {
			var content strings.Builder
			if *pkgName != "" {
				fmt.Fprintf(&content, "PACKAGE_NAME=\"%s\"\n", *pkgName)
			}
			if *pkgVersion != "" {
				fmt.Fprintf(&content, "PACKAGE_VERSION=\"%s\"\n", *pkgVersion)
			}
			content.WriteString("BUILT_MODULE_NAME[0]=\"nvidia\"\n")
			content.WriteString("DEST_MODULE_LOCATION[0]=\"/kernel/drivers/video\"\n")
			if err := os.WriteFile(target, []byte(content.String()), 0o644); err != nil {
				fmt.Fprintf(stderr, "cpio: %v\n", err)
				return 1
			}
		} else {
			file, err := os.OpenFile(target, os.O_CREATE|os.O_WRONLY, 0o644)
			if err != nil {
				fmt.Fprintf(stderr, "cpio: %v\n", err)
				return 1
			}
			_ = file.Close()
		}
		wrote = true
	}
	if !wrote {
		return 1
	}
	if scenario.DKMSExtractMode != "" {
		usr := filepath.Join(cwd, "usr")
		if info, err := os.Stat(usr); err == nil && info.IsDir() {
			if mode, err := strconv.ParseUint(scenario.DKMSExtractMode, 8, 32); err == nil {
				if err := os.Chmod(usr, os.FileMode(mode)); err != nil {
					return 1
				}
			}
		}
	}
	return 0
}

func handleSudoDriver(runtime *Runtime, plan sudoPlan, stdin io.Reader, stdout io.Writer, stderr io.Writer) (int, bool) {
	scenario := driverScenario(runtime)
	base := filepath.Base(plan.command)
	switch base {
	case "chmod":
		target := ""
		for _, arg := range plan.args {
			if !strings.HasPrefix(arg, "-") {
				target = arg
			}
		}
		if scenario.DKMSChmodExitCode != 0 && !strings.Contains(target, "stage") && !strings.Contains(target, ".tmp.") {
			return scenario.DKMSChmodExitCode, true
		}
		if scenario.ChmodExitCode != 0 {
			stageDir := os.Getenv("NVIDIA_STAGE_DIR")
			if target == stageDir || strings.Contains(target, ".tmp.") || strings.HasPrefix(target, stageDir+".") {
				return scenario.ChmodExitCode, true
			}
		}
		return 0, false
	case "cp":
		if scenario.VersionlockCopyExitCode != 0 && strings.Contains(strings.Join(plan.args, " "), "versionlock") {
			return scenario.VersionlockCopyExitCode, true
		}
		if scenario.ChmodExitCode != 0 {
			return 0, false
		}
		return 0, false
	}
	return 0, false
}
