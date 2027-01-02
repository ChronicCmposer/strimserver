package deployphase9

import (
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"

	"strimserver/tools/deploytest"
)

const fakeServerCert = "fixture-server-cert"
const fakeServerKey = "fixture-server-key"
const fakeCaCert = "fixture-ca-cert"

const fakeSsmStub = `fetch_ssm_securestring() {
   local param="$1" region="$2"
   if [ -n "${FAKE_FETCH_LOG:-}" ]; then
      printf '%s %s\n' "$param" "$region" >>"$FAKE_FETCH_LOG"
   fi
   if [ "$param" = "${FAKE_MISSING_PARAM:-}" ]; then
      printf 'stackctl-setup: ERROR: SSM GetParameter failed for %s\n' "$param" >&2
      return 1
   fi
   if [ "$param" = "${FAKE_EMPTY_PARAM:-}" ]; then
      return 0
   fi
   case "$param" in
      /strimserver/tls/server-cert) printf '%s' "${FAKE_SERVER_CERT}" ;;
      /strimserver/tls/server-key) printf '%s' "${FAKE_SERVER_KEY}" ;;
      /strimserver/tls/ca-cert) printf '%s' "${FAKE_CA_CERT}" ;;
      *) return 1 ;;
   esac
}
`

type tlsFixture struct {
	session   *deploytest.Session
	layout    deploytest.Layout
	stackctl  string
	nvmeMount string
	env       map[string]string
}

func shellQuote(value string) string {
	return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
}

func writePhase9File(t *testing.T, path string, content string, mode os.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", filepath.Dir(path), err)
	}
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatalf("chmod %s: %v", path, err)
	}
}

func newTLSFixture(t *testing.T) tlsFixture {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	session, err := deploytest.NewSession(deploytest.SessionOptions{BaseDir: t.TempDir()})
	if err != nil {
		t.Fatalf("NewSession: %v", err)
	}
	t.Cleanup(func() {
		if err := session.Close(); err != nil {
			t.Errorf("Session.Close: %v", err)
		}
	})
	nvmeMount := filepath.Join(session.Root, "nvme")
	if err := os.MkdirAll(nvmeMount, 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", nvmeMount, err)
	}
	return tlsFixture{
		session:   session,
		layout:    layout,
		stackctl:  filepath.Join(layout.WorkspaceDir, "deploy", "aws", "stackctl-setup.sh"),
		nvmeMount: nvmeMount,
		env: map[string]string{
			"NVME_MOUNT":               nvmeMount,
			"STACKCTL_REGION":          "us-east-2",
			"STRIMSERVER_SERVICE_USER": "strimserver-no-such-test-user",
			"FAKE_SERVER_CERT":         fakeServerCert,
			"FAKE_SERVER_KEY":          fakeServerKey,
			"FAKE_CA_CERT":             fakeCaCert,
		},
	}
}

func (fixture tlsFixture) run(t *testing.T, action string, overrides map[string]string) deploytest.RunResult {
	t.Helper()
	env := map[string]string{}
	for key, value := range fixture.env {
		env[key] = value
	}
	for key, value := range overrides {
		env[key] = value
	}
	content := "set -uo pipefail\nsource " + shellQuote(fixture.stackctl) + "\n" + fakeSsmStub + action + "\n"
	script := filepath.Join(fixture.session.WorkDir, "run_phase9.sh")
	if err := os.WriteFile(script, []byte(content), 0o644); err != nil {
		t.Fatalf("write wrapper: %v", err)
	}
	result, err := fixture.session.Run(deploytest.RunOptions{
		Script: script,
		Dir:    fixture.session.WorkDir,
		Env:    env,
	})
	if err != nil {
		t.Fatalf("run wrapper: %v", err)
	}
	return result
}

func (fixture tlsFixture) tlsPath(name string) string {
	return filepath.Join(fixture.nvmeMount, "tls", name)
}

func requirePhase9Success(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode != 0 {
		t.Fatalf("%s exited %d\nstdout:\n%s\nstderr:\n%s", context, result.ExitCode, result.Stdout, result.Stderr)
	}
}

func requirePhase9Failure(t *testing.T, result deploytest.RunResult, context string) {
	t.Helper()
	if result.ExitCode == 0 {
		t.Fatalf("%s succeeded, want failure\nstdout:\n%s\nstderr:\n%s", context, result.Stdout, result.Stderr)
	}
}

func assertNoTlsLeftovers(t *testing.T, nvmeMount string) {
	t.Helper()
	if _, err := os.Stat(filepath.Join(nvmeMount, "tls")); !os.IsNotExist(err) {
		t.Errorf("tls directory exists, want absent (err=%v)", err)
	}
	entries, err := os.ReadDir(nvmeMount)
	if err != nil {
		t.Fatalf("read nvme mount: %v", err)
	}
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), ".tls.") {
			t.Errorf("leftover TLS temp dir: %s", entry.Name())
		}
	}
}

func TestSsmJsonValueDecodesEscapes(t *testing.T) {
	tests := []struct {
		name  string
		input string
		want  string
	}{
		{
			name:  "pem newlines",
			input: `{"Parameter":{"Type":"SecureString","Value":"-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----\n","Version":3}}`,
			want:  "-----BEGIN CERTIFICATE-----\nQUJD\n-----END CERTIFICATE-----\n",
		},
		{
			name:  "json escapes",
			input: `{"Value":"quote:\" slash:\/ backslash:\\ tab:\t newline:\n cr:\r end"}`,
			want:  "quote:\" slash:/ backslash:\\ tab:\t newline:\n cr:\r end",
		},
		{
			name:  "unicode escapes",
			input: `{"Value":"A\u0042\u00e9\ud83d\ude00"}`,
			want:  "ABé\U0001F600",
		},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			fixture := newTLSFixture(t)
			result := fixture.run(t, `printf '%s' "$SSM_JSON" | ssm_json_value`, map[string]string{"SSM_JSON": test.input})
			requirePhase9Success(t, result, "ssm_json_value")
			if result.Stdout != test.want {
				t.Errorf("ssm_json_value output = %q, want %q", result.Stdout, test.want)
			}
		})
	}
}

func TestSsmJsonValueRejectsMalformedPayloads(t *testing.T) {
	for _, input := range []string{
		`{"Parameter":{}}`,
		`{"Value":"bad\qescape"}`,
		`{"Value":"unterminated}`,
		`{"Value":"\u12"}`,
	} {
		t.Run(input, func(t *testing.T) {
			fixture := newTLSFixture(t)
			result := fixture.run(t, `printf '%s' "$SSM_JSON" | ssm_json_value`, map[string]string{"SSM_JSON": input})
			requirePhase9Failure(t, result, "malformed ssm_json_value input")
		})
	}
}

func TestFetchTlsMaterialWritesPinnedFiles(t *testing.T) {
	fixture := newTLSFixture(t)
	fetchLog := filepath.Join(fixture.session.WorkDir, "fetch.log")
	result := fixture.run(t, `fetch_tls_material "$STACKCTL_REGION"`, map[string]string{"FAKE_FETCH_LOG": fetchLog})
	requirePhase9Success(t, result, "fetch_tls_material")

	for name, want := range map[string]string{
		"server.crt": fakeServerCert,
		"server.key": fakeServerKey,
		"ca.crt":     fakeCaCert,
	} {
		path := fixture.tlsPath(name)
		data, err := os.ReadFile(path)
		if err != nil {
			t.Fatalf("read %s: %v", path, err)
		}
		if string(data) != want {
			t.Errorf("%s content = %q, want %q", name, data, want)
		}
		info, err := os.Stat(path)
		if err != nil {
			t.Fatalf("stat %s: %v", path, err)
		}
		if info.Mode().Perm() != 0o600 {
			t.Errorf("%s mode = %04o, want 0600", name, info.Mode().Perm())
		}
		stat, ok := info.Sys().(*syscall.Stat_t)
		if !ok {
			t.Fatalf("%s stat type = %T", name, info.Sys())
		}
		if stat.Uid != 0 || stat.Gid != 0 {
			t.Errorf("%s owner = %d:%d, want 0:0", name, stat.Uid, stat.Gid)
		}
	}
	dirInfo, err := os.Stat(filepath.Dir(fixture.tlsPath("server.crt")))
	if err != nil {
		t.Fatalf("stat tls dir: %v", err)
	}
	if dirInfo.Mode().Perm() != 0o700 {
		t.Errorf("tls dir mode = %04o, want 0700", dirInfo.Mode().Perm())
	}
	logData, err := os.ReadFile(fetchLog)
	if err != nil {
		t.Fatalf("read fetch log: %v", err)
	}
	wantLog := strings.Join([]string{
		"/strimserver/tls/server-cert us-east-2",
		"/strimserver/tls/server-key us-east-2",
		"/strimserver/tls/ca-cert us-east-2",
	}, "\n") + "\n"
	if string(logData) != wantLog {
		t.Errorf("fetch log:\n%s\nwant:\n%s", logData, wantLog)
	}
}

func TestFetchTlsMaterialMissingParameterFailsClosed(t *testing.T) {
	for _, param := range []string{
		"/strimserver/tls/server-cert",
		"/strimserver/tls/server-key",
		"/strimserver/tls/ca-cert",
	} {
		t.Run(param, func(t *testing.T) {
			fixture := newTLSFixture(t)
			result := fixture.run(t, `fetch_tls_material "$STACKCTL_REGION"`, map[string]string{"FAKE_MISSING_PARAM": param})
			requirePhase9Failure(t, result, "missing "+param)
			if !strings.Contains(result.Stderr, "failed to fetch TLS parameter "+param) {
				t.Errorf("stderr missing TLS parameter diagnostic: %s", result.Stderr)
			}
			assertNoTlsLeftovers(t, fixture.nvmeMount)
		})
	}
}

func TestFetchTlsMaterialEmptyParameterFailsClosed(t *testing.T) {
	fixture := newTLSFixture(t)
	result := fixture.run(t, `fetch_tls_material "$STACKCTL_REGION"`, map[string]string{"FAKE_EMPTY_PARAM": "/strimserver/tls/server-key"})
	requirePhase9Failure(t, result, "empty key parameter")
	if !strings.Contains(result.Stderr, "empty TLS parameter /strimserver/tls/server-key") {
		t.Errorf("stderr missing empty-value diagnostic: %s", result.Stderr)
	}
	assertNoTlsLeftovers(t, fixture.nvmeMount)
}

func TestMainFailsBeforeDeployWhenTlsMaterialMissing(t *testing.T) {
	for _, param := range []string{
		"/strimserver/tls/server-cert",
		"/strimserver/tls/server-key",
		"/strimserver/tls/ca-cert",
	} {
		t.Run(param, func(t *testing.T) {
			fixture := newTLSFixture(t)
			marker := filepath.Join(fixture.session.WorkDir, "deploy-started")
			writePhase9File(t, filepath.Join(fixture.nvmeMount, "deploy.sh"),
				"#!/usr/bin/env bash\nprintf started > \"$DEPLOY_MARKER\"\n", 0o755)
			action := `require_cmd() { :; }
mount_instance_store() { :; }
stage_bundle() { :; }
render_env() { :; }
resolve_region() { printf '%s' us-east-2; }
main "$@"
`
			result := fixture.run(t, action, map[string]string{
				"FAKE_MISSING_PARAM": param,
				"DEPLOY_MARKER":      marker,
			})
			requirePhase9Failure(t, result, "main missing "+param)
			if !strings.Contains(result.Stderr, "failed to fetch TLS parameter "+param) {
				t.Errorf("stderr missing diagnostic for %s: %s", param, result.Stderr)
			}
			if _, err := os.Stat(marker); !os.IsNotExist(err) {
				t.Errorf("deploy.sh ran despite missing %s (marker err=%v)", param, err)
			}
			assertNoTlsLeftovers(t, fixture.nvmeMount)
		})
	}
}

func TestMainFetchesTlsBeforeExecDeploy(t *testing.T) {
	fixture := newTLSFixture(t)
	marker := filepath.Join(fixture.session.WorkDir, "deploy-started")
	writePhase9File(t, filepath.Join(fixture.nvmeMount, "deploy.sh"),
		"#!/usr/bin/env bash\nprintf started > \"$DEPLOY_MARKER\"\n", 0o755)
	action := `require_cmd() { :; }
mount_instance_store() { :; }
stage_bundle() { :; }
render_env() { :; }
resolve_region() { printf '%s' us-east-2; }
main "$@"
`
	result := fixture.run(t, action, map[string]string{"DEPLOY_MARKER": marker})
	requirePhase9Success(t, result, "main success path")
	if _, err := os.Stat(marker); err != nil {
		t.Fatalf("deploy.sh did not run after TLS fetch: %v", err)
	}
	for _, path := range []string{
		fixture.tlsPath("server.crt"),
		fixture.tlsPath("server.key"),
		fixture.tlsPath("ca.crt"),
	} {
		if _, err := os.Stat(path); err != nil {
			t.Errorf("TLS file %s missing before deploy: %v", path, err)
		}
	}
}

func readPhase9WorkspaceFile(t *testing.T, relative string) string {
	t.Helper()
	layout, err := deploytest.DiscoverLayout()
	if err != nil {
		t.Fatalf("DiscoverLayout: %v", err)
	}
	data, err := os.ReadFile(filepath.Join(layout.WorkspaceDir, filepath.FromSlash(relative)))
	if err != nil {
		t.Fatalf("read %s: %v", relative, err)
	}
	return string(data)
}

func parseEnvExample(t *testing.T, content string) map[string]string {
	t.Helper()
	values := map[string]string{}
	for _, line := range strings.Split(content, "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		key, value, ok := strings.Cut(line, "=")
		if !ok {
			continue
		}
		values[strings.TrimSpace(key)] = strings.Trim(strings.TrimSpace(value), `"`)
	}
	return values
}

func TestPhase9ServerEnvExampleAndUnitContract(t *testing.T) {
	example := readPhase9WorkspaceFile(t, "core/strimserver.env.example")
	values := parseEnvExample(t, example)
	wantEnv := map[string]string{
		"CONTROLLER_TLS_CERT_FILE":     "/run/secrets/tls/server.crt",
		"CONTROLLER_TLS_KEY_FILE":      "/run/secrets/tls/server.key",
		"CONTROLLER_TLS_CA_FILE":       "/run/secrets/tls/ca.crt",
		"INGEST_CREDENTIAL_CLIENT_CNS": "streamer-mac",
		"SRT_LATENCY_FLOOR_MS":         "20",
		"UDP_PROBE_PORT":               "9001",
		"LATENCY_FORMULA_MULTIPLIER":   "4",
		"LATENCY_FORMULA_OFFSET_MS":    "20",
		"LATENCY_FORMULA_MIN_MS":       "60",
		"LATENCY_FORMULA_MAX_MS":       "1000",
	}
	for key, want := range wantEnv {
		if got := values[key]; got != want {
			t.Errorf("env example %s = %q, want %q", key, got, want)
		}
	}
	for _, key := range []string{"CONTROLLER_TLS_CERT_FILE", "CONTROLLER_TLS_KEY_FILE", "CONTROLLER_TLS_CA_FILE"} {
		if strings.HasPrefix(values[key], "/mnt/nvme/") {
			t.Errorf("env example %s points at host path %q, want container mount", key, values[key])
		}
	}
	unit := readPhase9WorkspaceFile(t, "deploy/aws/strimserver-v2.service.template")
	for _, want := range []string{
		"--mount type=bind,src=/mnt/nvme/tls,dst=/run/secrets/tls,options=rbind:ro",
		"--mount type=bind,src=/mnt/nvme/srt-passphrase,dst=/run/secrets/srt-passphrase,options=rbind:ro",
		"--mount type=bind,src=/mnt/nvme/config/strimserver.env,dst=/strimserver.env,options=rbind:rw",
	} {
		if !strings.Contains(unit, want) {
			t.Errorf("v2 unit missing mount %q", want)
		}
	}
}

func TestPhase9DeployIngressConfigIncludesUdpProbe(t *testing.T) {
	content := readPhase9WorkspaceFile(t, "deploy/aws/.env.example")
	values := parseEnvExample(t, content)
	operatorCidr := values["OPERATOR_CIDR"]
	if operatorCidr == "" {
		t.Fatal("deploy/aws/.env.example missing OPERATOR_CIDR")
	}
	wantRules := map[string]string{
		"INGRESS_TCP": "4000:" + operatorCidr + ",2222:" + operatorCidr,
		"INGRESS_UDP": "9000:" + operatorCidr + ",9001:" + operatorCidr,
	}
	for key, want := range wantRules {
		if got := values[key]; got != want {
			t.Errorf("%s = %q, want %q", key, got, want)
		}
	}
	for _, rule := range strings.Split(values["INGRESS_UDP"], ",") {
		port, cidr, ok := strings.Cut(rule, ":")
		if !ok {
			t.Fatalf("malformed UDP ingress rule %q", rule)
		}
		if strings.Contains(cidr, "0.0.0.0/0") || strings.Contains(cidr, "::/0") {
			t.Errorf("UDP port %s opened to the world: %s", port, cidr)
		}
	}
	infra := readPhase9WorkspaceFile(t, "deploy/stackctl-infra.yaml")
	for index := 0; index <= 7; index++ {
		suffix := string(rune('0' + index))
		for _, want := range []string{
			"IngressUdpPort" + suffix,
			"IngressUdpCidr" + suffix,
			"HasIngressUdp" + suffix,
			"UdpIngress" + suffix,
		} {
			if !strings.Contains(infra, want) {
				t.Errorf("infra template missing indexed UDP ingress symbol %s", want)
			}
		}
	}
}

func TestPhase9OperatorPolicyScopesTlsSsmParameters(t *testing.T) {
	policy := readPhase9WorkspaceFile(t, "deploy/stackctl-operator.yaml")
	for _, want := range []string{
		"Sid: OnboxSecretRead",
		"parameter/${ProjectName}/twitch-stream-key",
		"parameter/${ProjectName}/tls/*",
		"Sid: TlsSecretManage",
		"ssm:PutParameter",
		"parameter/${ProjectName}/ddns/password",
	} {
		if !strings.Contains(policy, want) {
			t.Errorf("operator template missing %q", want)
		}
	}
	for _, broad := range []string{
		"Resource: !Sub arn:aws:ssm:${AWS::Region}:${AWS::AccountId}:parameter/${ProjectName}/*",
		"Resource: !Sub arn:aws:ssm:*:${AWS::AccountId}:parameter/${ProjectName}/*",
	} {
		if strings.Contains(policy, broad) {
			t.Errorf("SSM secret statement remains project-wide: %s", broad)
		}
	}
}

func TestPhase9DeployExamplesContainNoKeyMaterial(t *testing.T) {
	for _, relative := range []string{
		"core/strimserver.env.example",
		"deploy/aws/.env.example",
		"deploy/aws/strimserver-v2.service.template",
	} {
		content := readPhase9WorkspaceFile(t, relative)
		for _, marker := range []string{"BEGIN CERTIFICATE", "BEGIN PRIVATE KEY", "BEGIN EC PRIVATE KEY"} {
			if strings.Contains(content, marker) {
				t.Errorf("%s contains PEM key material marker %q", relative, marker)
			}
		}
	}
}
