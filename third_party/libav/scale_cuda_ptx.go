// Command scale_cuda_ptx turns libavfilter/vf_scale_cuda.cu into the C array
// libavfilter's vf_scale_cuda.c links (ff_vf_scale_cuda_ptx_data /
// ff_vf_scale_cuda_ptx_len).
//
// It runs the pinned NVIDIA nvcc and bin2c in place, with no merged CUDA_HOME.
// nvcc -ptx still runs a host preprocessor, so -ccbin points at our own hermetic
// zig launcher (a declared action input); the launcher execs the declared zig
// binary with an action-local cache. There is no non-hermetic host compiler, no
// external coreutils, and every scratch file is created with os.MkdirTemp and
// every symbol rewrite is done in-process.
package main

import (
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

type options struct {
	nvcc             string
	bin2c            string
	cicc             string
	libdevice        string
	zig              string
	zigCCBin         string
	nvccDefine       string
	gencode          string
	cudartInclude    string
	crtInclude       string
	ffnvcodecInclude string
	source           string
	output           string
}

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintf(os.Stderr, "scale_cuda_ptx: %v\n", err)
		os.Exit(1)
	}
}

func run(argv []string) error {
	opts, err := parseFlags(argv)
	if err != nil {
		return err
	}
	if err := opts.validate(); err != nil {
		return err
	}

	outputDir := filepath.Dir(opts.output)
	if err := os.MkdirAll(outputDir, 0o755); err != nil {
		return fmt.Errorf("create output directory %q: %w", outputDir, err)
	}

	scratch, err := os.MkdirTemp(outputDir, ".scale_cuda_ptx-")
	if err != nil {
		return fmt.Errorf("create scratch directory under %q: %w", outputDir, err)
	}
	defer os.RemoveAll(scratch)

	base := strings.TrimSuffix(filepath.Base(opts.source), ".cu")
	ptxPath := filepath.Join(scratch, base+".ptx")
	if err := runNvcc(opts, ptxPath, scratch); err != nil {
		return err
	}

	raw, err := runBin2c(opts, base+"_ptx", ptxPath, scratch)
	if err != nil {
		return err
	}

	rewritten, err := rewriteSymbols(raw, base)
	if err != nil {
		return err
	}

	if err := os.WriteFile(opts.output, rewritten, 0o644); err != nil {
		return fmt.Errorf("write %q: %w", opts.output, err)
	}
	return nil
}

func parseFlags(argv []string) (options, error) {
	var opts options
	fs := flag.NewFlagSet("scale_cuda_ptx", flag.ContinueOnError)
	fs.StringVar(&opts.nvcc, "nvcc", "", "path to the pinned nvcc")
	fs.StringVar(&opts.bin2c, "bin2c", "", "path to the pinned bin2c")
	fs.StringVar(&opts.cicc, "cicc", "", "path to the pinned cicc")
	fs.StringVar(&opts.libdevice, "libdevice", "", "path to libdevice.10.bc")
	fs.StringVar(&opts.zig, "zig", "", "path to the declared zig binary")
	fs.StringVar(&opts.zigCCBin, "zig-ccbin", "", "hermetic zig launcher used as nvcc -ccbin")
	fs.StringVar(&opts.nvccDefine, "nvcc-define", "", "extra -D define passed to nvcc host preprocessing")
	fs.StringVar(&opts.gencode, "gencode", "", "nvcc -gencode value (arch=...,code=...)")
	fs.StringVar(&opts.cudartInclude, "cudart-include", "", "cuda_cudart include root")
	fs.StringVar(&opts.crtInclude, "crt-include", "", "cuda_crt include root")
	fs.StringVar(&opts.ffnvcodecInclude, "ffnvcodec-include", "", "nv-codec-headers include root")
	fs.StringVar(&opts.source, "source", "", "the .cu to compile")
	fs.StringVar(&opts.output, "output", "", "the .ptx.c to write")
	if err := fs.Parse(argv); err != nil {
		return options{}, fmt.Errorf("parse flags: %w", err)
	}
	if fs.NArg() != 0 {
		return options{}, fmt.Errorf("unexpected positional arguments: %v", fs.Args())
	}
	return opts, nil
}

func (o options) validate() error {
	required := []struct {
		name  string
		value string
	}{
		{"--nvcc", o.nvcc},
		{"--bin2c", o.bin2c},
		{"--cicc", o.cicc},
		{"--libdevice", o.libdevice},
		{"--zig", o.zig},
		{"--zig-ccbin", o.zigCCBin},
		{"--nvcc-define", o.nvccDefine},
		{"--gencode", o.gencode},
		{"--cudart-include", o.cudartInclude},
		{"--crt-include", o.crtInclude},
		{"--ffnvcodec-include", o.ffnvcodecInclude},
		{"--source", o.source},
		{"--output", o.output},
	}
	for _, req := range required {
		if req.value == "" {
			return fmt.Errorf("missing required flag %s", req.name)
		}
	}
	return nil
}

func runNvcc(opts options, ptxPath, scratch string) error {
	if _, err := os.Stat(opts.zigCCBin); err != nil {
		return fmt.Errorf("hermetic zig ccbin launcher %q is not present in the action sandbox: %w", opts.zigCCBin, err)
	}
	if _, err := os.Stat(opts.zig); err != nil {
		return fmt.Errorf("declared zig binary %q is not present in the action sandbox: %w", opts.zig, err)
	}
	libavRoot := filepath.Dir(filepath.Dir(opts.source))

	args := []string{
		"--dont-use-profile",
		"--libdevice-directory=" + filepath.Dir(opts.libdevice),
		"-ccbin", opts.zigCCBin,
		opts.nvccDefine,
		"-I" + opts.cudartInclude,
		"-I" + opts.crtInclude,
		"-I" + opts.ffnvcodecInclude,
		"-I" + libavRoot,
		"-gencode", opts.gencode,
		"-O2",
		"-ptx",
		"-c",
		"-o", ptxPath,
		opts.source,
	}

	cmd := exec.Command(opts.nvcc, args...)
	cmd.Env = nvccEnv(opts, scratch)
	if output, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("nvcc %s failed: %w\n%s", opts.source, err, output)
	}
	return nil
}

// actionEnv builds the minimal, action-local environment shared by nvcc and
// bin2c. HOME and TMPDIR are the action's scratch directory, so temp files stay
// inside the sandbox. It never forwards the ambient PATH, HOME, or TMPDIR.
func actionEnv(scratch string, extra ...string) []string {
	env := []string{
		"HOME=" + scratch,
		"TMPDIR=" + scratch,
	}
	return append(env, extra...)
}

// nvccEnv adds the nvcc-specific bindings. CICC_PATH points nvcc at cicc, which
// the pinned archives keep in a separate repository. LIBAV_ZIG tells the zig
// ccbin launcher which declared binary to exec. PATH contains only the declared
// nvcc bin directory: -ccbin supplies the host preprocessor explicitly, so
// neither /usr/bin nor the ambient PATH is ever consulted.
func nvccEnv(opts options, scratch string) []string {
	return actionEnv(scratch,
		"CICC_PATH="+filepath.Dir(opts.cicc),
		"LIBAV_ZIG="+opts.zig,
		"PATH="+filepath.Dir(opts.nvcc),
	)
}

// runBin2c returns bin2c's stdout, which is the generated C source. stderr must
// never enter the artifact, so it is captured only to enrich a failure message.
func runBin2c(opts options, name, ptxPath, scratch string) ([]byte, error) {
	cmd := exec.Command(opts.bin2c, "-n", name, "-l", ptxPath)
	cmd.Env = actionEnv(scratch, "PATH="+filepath.Dir(opts.bin2c))
	output, err := cmd.Output()
	if err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) {
			return nil, fmt.Errorf("bin2c on %q failed: %w\n%s", ptxPath, err, exitErr.Stderr)
		}
		return nil, fmt.Errorf("bin2c on %q failed: %w", ptxPath, err)
	}
	if len(output) == 0 {
		return nil, errors.New("bin2c produced no output")
	}
	return output, nil
}

func rewriteSymbols(raw []byte, base string) ([]byte, error) {
	arraySymbol := "unsigned char " + base + "_ptx[]"
	lengthSymbol := "uint32_t " + base + "_ptxLength = "
	dataSymbol := "const unsigned char ff_" + base + "_ptx_data[]"
	lenSymbol := "const unsigned int ff_" + base + "_ptx_len = "
	text := string(raw)
	if !strings.Contains(text, arraySymbol) {
		return nil, fmt.Errorf("bin2c output is missing %q", arraySymbol)
	}
	if !strings.Contains(text, lengthSymbol) {
		return nil, fmt.Errorf("bin2c output is missing %q", lengthSymbol)
	}
	text = strings.Replace(text, arraySymbol, dataSymbol, 1)
	text = strings.Replace(text, lengthSymbol, lenSymbol, 1)
	return []byte(text), nil
}
