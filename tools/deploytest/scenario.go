package deploytest

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

const ScenarioVersion = 1

type Response struct {
	ExitCode int    `json:"exit_code,omitempty"`
	Stdout   string `json:"stdout,omitempty"`
	Stderr   string `json:"stderr,omitempty"`
}

type SystemctlUnit struct {
	Exists        bool              `json:"exists,omitempty"`
	Active        bool              `json:"active,omitempty"`
	Enabled       bool              `json:"enabled,omitempty"`
	FragmentPath  string            `json:"fragment_path,omitempty"`
	Properties    map[string]string `json:"properties,omitempty"`
	StopStuck     bool              `json:"stop_stuck,omitempty"`
	StartExitCode int               `json:"start_exit_code,omitempty"`
}

type RPMHeaderOverride struct {
	Name     *string `json:"name,omitempty"`
	Version  *string `json:"version,omitempty"`
	Release  *string `json:"release,omitempty"`
	Arch     *string `json:"arch,omitempty"`
	ExitCode int     `json:"exit_code,omitempty"`
}

type DriverScenario struct {
	DriverVersion                string                       `json:"driver_version,omitempty"`
	KernelModuleVariant          string                       `json:"kernel_module_variant,omitempty"`
	RPMInstalled                 bool                         `json:"rpm_installed,omitempty"`
	RunManaged                   bool                         `json:"run_managed,omitempty"`
	PackageAvailable             *bool                        `json:"package_available,omitempty"`
	UninstallExitCode            int                          `json:"uninstall_exit_code,omitempty"`
	RmmodBusy                    bool                         `json:"rmmod_busy,omitempty"`
	ModprobeRemovePartial        string                       `json:"modprobe_remove_partial,omitempty"`
	ModprobeExitCode             int                          `json:"modprobe_exit_code,omitempty"`
	DNFExitCode                  int                          `json:"dnf_exit_code,omitempty"`
	DNFDownloadOnlyExitCode      int                          `json:"dnf_downloadonly_exit_code,omitempty"`
	DNFClosureIncomplete         bool                         `json:"dnf_closure_incomplete,omitempty"`
	DNFKeyMissing                bool                         `json:"dnf_key_missing,omitempty"`
	DNFEmpty                     bool                         `json:"dnf_empty,omitempty"`
	DNFDownloadOnlyChmod         string                       `json:"dnf_downloadonly_chmod,omitempty"`
	DNFStageStderr               string                       `json:"dnf_stage_stderr,omitempty"`
	OptionalDownloadExitCode     int                          `json:"optional_download_exit_code,omitempty"`
	DNFUpgradesDriver            *bool                        `json:"dnf_upgrades_driver,omitempty"`
	DNFDKMSInstallRegisters      bool                         `json:"dnf_dkms_install_registers,omitempty"`
	ChmodExitCode                int                          `json:"chmod_exit_code,omitempty"`
	RPMUnreadable                bool                         `json:"rpm_unreadable,omitempty"`
	NEVRA                        string                       `json:"nevra,omitempty"`
	ProcVersion                  *string                      `json:"proc_version,omitempty"`
	ProcVersionStuck             bool                         `json:"proc_version_stuck,omitempty"`
	Modules                      []string                     `json:"modules,omitempty"`
	Holder                       bool                         `json:"holder,omitempty"`
	DepmodExitCode               int                          `json:"depmod_exit_code,omitempty"`
	SmiExitCode                  int                          `json:"smi_exit_code,omitempty"`
	SmiMissing                   bool                         `json:"smi_missing,omitempty"`
	FirmwareMissing              bool                         `json:"firmware_missing,omitempty"`
	DeviceMissing                bool                         `json:"device_missing,omitempty"`
	DKMSStatus                   string                       `json:"dkms_status,omitempty"`
	DKMSExitCode                 int                          `json:"dkms_exit_code,omitempty"`
	DKMSStatusExitCode           int                          `json:"dkms_status_exit_code,omitempty"`
	DKMSRemoveExitCode           int                          `json:"dkms_remove_exit_code,omitempty"`
	DKMSRPMPresent               bool                         `json:"dkms_rpm_present,omitempty"`
	DKMSPayload                  bool                         `json:"dkms_payload,omitempty"`
	DKMSConfMissing              bool                         `json:"dkms_conf_missing,omitempty"`
	DKMSToolMissing              bool                         `json:"dkms_tool_missing,omitempty"`
	DKMSBuildExitCode            int                          `json:"dkms_build_exit_code,omitempty"`
	DKMSSourceLayout             string                       `json:"dkms_source_layout,omitempty"`
	DKMSPackageName              *string                      `json:"dkms_package_name,omitempty"`
	DKMSPackageVersion           *string                      `json:"dkms_package_version,omitempty"`
	DKMSCleanupExitCode          int                          `json:"dkms_cleanup_exit_code,omitempty"`
	DKMSAddQuiet                 bool                         `json:"dkms_add_quiet,omitempty"`
	DKMSBuildStdout              string                       `json:"dkms_build_stdout,omitempty"`
	DKMSBuildStderr              string                       `json:"dkms_build_stderr,omitempty"`
	DKMSMakeLog                  string                       `json:"dkms_make_log,omitempty"`
	DKMSExtractMode              string                       `json:"dkms_extract_mode,omitempty"`
	DKMSChmodExitCode            int                          `json:"dkms_chmod_exit_code,omitempty"`
	StageIncludeDKMS             bool                         `json:"stage_include_dkms,omitempty"`
	StageIncludeBuildPrereqs     bool                         `json:"stage_include_build_prereqs,omitempty"`
	StageIncludeKernelPrereqs    bool                         `json:"stage_include_kernel_prereqs,omitempty"`
	KernelPrereqFlavor           string                       `json:"kernel_prereq_flavor,omitempty"`
	KernelPrereqPrefix           string                       `json:"kernel_prereq_prefix,omitempty"`
	KernelPrereqPackageInstalled *bool                        `json:"kernel_prereq_package_installed,omitempty"`
	KernelBuildTreePresent       *bool                        `json:"kernel_build_tree_present,omitempty"`
	RepoqueryKernelDevel         string                       `json:"repoquery_kernel_devel,omitempty"`
	RepoqueryKernelHeaders       string                       `json:"repoquery_kernel_headers,omitempty"`
	RepoqueryKernel612Devel      string                       `json:"repoquery_kernel612_devel,omitempty"`
	RepoqueryKernel612Headers    string                       `json:"repoquery_kernel612_headers,omitempty"`
	StageIncludeSelinux          bool                         `json:"stage_include_selinux,omitempty"`
	SelinuxPayloadHasDriver      bool                         `json:"selinux_payload_has_driver,omitempty"`
	KernelHeadersMissing         bool                         `json:"kernel_headers_missing,omitempty"`
	KernelDevelMissing           bool                         `json:"kernel_devel_missing,omitempty"`
	PayloadMissingModule         bool                         `json:"payload_missing_module,omitempty"`
	ModinfoMissing               bool                         `json:"modinfo_missing,omitempty"`
	ModinfoRequiresRoot          bool                         `json:"modinfo_requires_root,omitempty"`
	VersionlockCopyExitCode      int                          `json:"versionlock_copy_exit_code,omitempty"`
	VersionlockTeeExitCode       int                          `json:"versionlock_tee_exit_code,omitempty"`
	StrimserverActive            *bool                        `json:"strimserver_active,omitempty"`
	FabricmanagerUnit            bool                         `json:"fabricmanager_unit,omitempty"`
	FabricmanagerActive          bool                         `json:"fabricmanager_active,omitempty"`
	FabricmanagerFragment        string                       `json:"fabricmanager_fragment,omitempty"`
	FabricmanagerStartExitCode   int                          `json:"fabricmanager_start_exit_code,omitempty"`
	PersistencedUnit             *bool                        `json:"persistenced_unit,omitempty"`
	PersistencedActive           *bool                        `json:"persistenced_active,omitempty"`
	PersistencedFragment         string                       `json:"persistenced_fragment,omitempty"`
	PersistencedStartExitCode    int                          `json:"persistenced_start_exit_code,omitempty"`
	UnitOwnerFabricmanager       string                       `json:"unit_owner_fabricmanager,omitempty"`
	UnitOwnerPersistenced        string                       `json:"unit_owner_persistenced,omitempty"`
	RepoqueryFabricmanager       string                       `json:"repoquery_fabricmanager,omitempty"`
	RepoqueryPersistenced        string                       `json:"repoquery_persistenced,omitempty"`
	RepoqueryExitCode            int                          `json:"repoquery_exit_code,omitempty"`
	DCGMUnit                     bool                         `json:"dcgm_unit,omitempty"`
	DCGMExporterUnit             bool                         `json:"dcgm_exporter_unit,omitempty"`
	DCGMActive                   bool                         `json:"dcgm_active,omitempty"`
	DCGMExporterActive           bool                         `json:"dcgm_exporter_active,omitempty"`
	DCGMStuck                    bool                         `json:"dcgm_stuck,omitempty"`
	DCGMExporterStuck            bool                         `json:"dcgm_exporter_stuck,omitempty"`
	ContainerdActive             *bool                        `json:"containerd_active,omitempty"`
	UVMVersionOverride           string                       `json:"uvm_version_override,omitempty"`
	StaleUVMVersion              string                       `json:"stale_uvm_version,omitempty"`
	RPMHeaderOverrides           map[string]RPMHeaderOverride `json:"rpm_header_overrides,omitempty"`
}

type SystemctlScenario struct {
	Units       map[string]SystemctlUnit `json:"units,omitempty"`
	BlockStarts []string                 `json:"block_starts,omitempty"`
}

type CtrScenario struct {
	FailImportImages []string          `json:"fail_import_images,omitempty"`
	ImportBarrier    int               `json:"import_barrier,omitempty"`
	BlockImports     []string          `json:"block_imports,omitempty"`
	ImportRefs       map[string]string `json:"import_refs,omitempty"`
}

type NvidiaScenario struct {
	DriverVersion string   `json:"driver_version,omitempty"`
	ComputeCap    string   `json:"compute_cap,omitempty"`
	CDIOutput     string   `json:"cdi_output,omitempty"`
	LoadedModules []string `json:"loaded_modules,omitempty"`
}

type UnameScenario struct {
	Machine string `json:"machine,omitempty"`
	Release string `json:"release,omitempty"`
}

type IMDSScenario struct {
	Token        string `json:"token,omitempty"`
	PublicIP     string `json:"public_ip,omitempty"`
	InstanceType string `json:"instance_type,omitempty"`
}

type ResponseRule struct {
	Command    string   `json:"command"`
	ArgsPrefix []string `json:"args_prefix,omitempty"`
	ArgsSuffix []string `json:"args_suffix,omitempty"`
	Response   Response `json:"response"`
}

type Scenario struct {
	Version       int                 `json:"version"`
	Responses     map[string]Response `json:"responses,omitempty"`
	ResponseRules []ResponseRule      `json:"response_rules,omitempty"`
	Systemctl     *SystemctlScenario  `json:"systemctl,omitempty"`
	Sysroot       string              `json:"sysroot,omitempty"`
	Ctr           *CtrScenario        `json:"ctr,omitempty"`
	Nvidia        *NvidiaScenario     `json:"nvidia,omitempty"`
	Uname         *UnameScenario      `json:"uname,omitempty"`
	IMDS          *IMDSScenario       `json:"imds,omitempty"`
	Driver        *DriverScenario    `json:"driver,omitempty"`
}

func NormalizeScenario(scenario Scenario) Scenario {
	if scenario.Version == 0 {
		scenario.Version = ScenarioVersion
	}
	return scenario
}

func ValidateScenario(scenario Scenario) error {
	if scenario.Version != ScenarioVersion {
		return fmt.Errorf("unsupported scenario version %d (want %d)", scenario.Version, ScenarioVersion)
	}
	names := make([]string, 0, len(scenario.Responses))
	for name := range scenario.Responses {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		if name == "" {
			return errors.New("scenario response key must not be empty")
		}
		response := scenario.Responses[name]
		if response.ExitCode < 0 || response.ExitCode > 255 {
			return fmt.Errorf("scenario response %q exit_code %d is outside 0..255", name, response.ExitCode)
		}
	}
	if scenario.Systemctl != nil {
		for unit := range scenario.Systemctl.Units {
			if unit == "" {
				return errors.New("scenario systemctl unit name must not be empty")
			}
		}
		for index, unit := range scenario.Systemctl.BlockStarts {
			if unit == "" || strings.ContainsAny(unit, "\n\x00") {
				return fmt.Errorf("scenario systemctl block_starts[%d] must be a single-line unit name", index)
			}
		}
	}
	if scenario.Sysroot != "" && !filepath.IsAbs(scenario.Sysroot) {
		return fmt.Errorf("scenario sysroot %q must be absolute", scenario.Sysroot)
	}
	if scenario.Ctr != nil {
		for index, image := range scenario.Ctr.FailImportImages {
			if image == "" {
				return fmt.Errorf("scenario ctr fail_import_images[%d] must not be empty", index)
			}
		}
		if scenario.Ctr.ImportBarrier < 0 {
			return fmt.Errorf("scenario ctr import_barrier %d must not be negative", scenario.Ctr.ImportBarrier)
		}
		for index, image := range scenario.Ctr.BlockImports {
			if image == "" || strings.ContainsAny(image, "\n\x00") {
				return fmt.Errorf("scenario ctr block_imports[%d] must be a single-line image name", index)
			}
		}
		if len(scenario.Ctr.ImportRefs) > 0 {
			images := make([]string, 0, len(scenario.Ctr.ImportRefs))
			for image := range scenario.Ctr.ImportRefs {
				images = append(images, image)
			}
			sort.Strings(images)
			for _, image := range images {
				ref := scenario.Ctr.ImportRefs[image]
				if image == "" || strings.ContainsAny(image, "\n\x00") {
					return fmt.Errorf("scenario ctr import_refs image name %q must be a single-line value", image)
				}
				if ref == "" || strings.ContainsAny(ref, "\n\x00") {
					return fmt.Errorf("scenario ctr import_refs[%q] must be a single-line ref", image)
				}
			}
		}
	}
	if scenario.Uname != nil {
		if scenario.Uname.Machine != "" && strings.ContainsAny(scenario.Uname.Machine, "\n\x00") {
			return fmt.Errorf("scenario uname machine %q must be a single-line value", scenario.Uname.Machine)
		}
		if scenario.Uname.Release != "" && strings.ContainsAny(scenario.Uname.Release, "\n\x00") {
			return fmt.Errorf("scenario uname release %q must be a single-line value", scenario.Uname.Release)
		}
	}
	if scenario.Nvidia != nil {
		if scenario.Nvidia.DriverVersion != "" && strings.ContainsAny(scenario.Nvidia.DriverVersion, "\n\x00") {
			return fmt.Errorf("scenario nvidia driver_version %q must be a single-line value", scenario.Nvidia.DriverVersion)
		}
		if scenario.Nvidia.ComputeCap != "" && strings.ContainsAny(scenario.Nvidia.ComputeCap, "\n\x00") {
			return fmt.Errorf("scenario nvidia compute_cap %q must be a single-line value", scenario.Nvidia.ComputeCap)
		}
		for index, module := range scenario.Nvidia.LoadedModules {
			if module == "" || strings.ContainsAny(module, "\n\x00") {
				return fmt.Errorf("scenario nvidia loaded_modules[%d] must be a single-line module name", index)
			}
		}
	}
	if scenario.Driver != nil {
		for _, field := range []struct {
			name  string
			value string
		}{
			{name: "dkms_status", value: scenario.Driver.DKMSStatus},
			{name: "dkms_source_layout", value: scenario.Driver.DKMSSourceLayout},
			{name: "dkms_extract_mode", value: scenario.Driver.DKMSExtractMode},
			{name: "nevra", value: scenario.Driver.NEVRA},
		} {
			if strings.ContainsAny(field.value, "\x00") {
				return fmt.Errorf("scenario driver %s must not contain NUL", field.name)
			}
		}
	}
	if scenario.IMDS != nil {
		for _, field := range []struct {
			name  string
			value string
		}{
			{name: "token", value: scenario.IMDS.Token},
			{name: "public_ip", value: scenario.IMDS.PublicIP},
			{name: "instance_type", value: scenario.IMDS.InstanceType},
		} {
			if strings.ContainsAny(field.value, "\n\x00") {
				return fmt.Errorf("scenario imds %s must be a single-line value", field.name)
			}
		}
	}
	for index, rule := range scenario.ResponseRules {
		if rule.Command == "" {
			return fmt.Errorf("scenario response rule %d command must not be empty", index)
		}
		if rule.Response.ExitCode < 0 || rule.Response.ExitCode > 255 {
			return fmt.Errorf("scenario response rule %d exit_code %d is outside 0..255", index, rule.Response.ExitCode)
		}
	}
	return nil
}

func MarshalScenario(scenario Scenario) ([]byte, error) {
	normalized := NormalizeScenario(scenario)
	if err := ValidateScenario(normalized); err != nil {
		return nil, err
	}
	data, err := json.MarshalIndent(normalized, "", "  ")
	if err != nil {
		return nil, fmt.Errorf("marshal scenario: %w", err)
	}
	return append(data, '\n'), nil
}

func UnmarshalScenario(data []byte) (Scenario, error) {
	var scenario Scenario
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&scenario); err != nil {
		return Scenario{}, fmt.Errorf("decode scenario: %w", err)
	}
	var extra any
	if err := decoder.Decode(&extra); !errors.Is(err, io.EOF) {
		if err == nil {
			return Scenario{}, errors.New("decode scenario: trailing data")
		}
		return Scenario{}, fmt.Errorf("decode scenario trailing data: %w", err)
	}
	if scenario.Version == 0 {
		return Scenario{}, errors.New("decode scenario: version is required")
	}
	if err := ValidateScenario(scenario); err != nil {
		return Scenario{}, err
	}
	return scenario, nil
}

func WriteScenarioFile(path string, scenario Scenario) error {
	data, err := MarshalScenario(scenario)
	if err != nil {
		return err
	}
	dir := filepath.Dir(path)
	temp, err := os.CreateTemp(dir, ".scenario-*.tmp")
	if err != nil {
		return fmt.Errorf("create scenario temp: %w", err)
	}
	tempName := temp.Name()
	defer os.Remove(tempName)
	if _, err := temp.Write(data); err != nil {
		temp.Close()
		return fmt.Errorf("write scenario temp: %w", err)
	}
	if err := temp.Close(); err != nil {
		return fmt.Errorf("close scenario temp: %w", err)
	}
	if err := os.Rename(tempName, path); err != nil {
		return fmt.Errorf("install scenario: %w", err)
	}
	return nil
}

func ReadScenarioFile(path string) (Scenario, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return Scenario{}, fmt.Errorf("read scenario %s: %w", path, err)
	}
	return UnmarshalScenario(data)
}
