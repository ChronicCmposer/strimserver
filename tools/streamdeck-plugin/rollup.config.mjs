import commonjs from "@rollup/plugin-commonjs";
import nodeResolve from "@rollup/plugin-node-resolve";
import typescript from "@rollup/plugin-typescript";

const sdPlugin = "com.chroniccmposer.strimserver.sdPlugin";

// Build metadata is generated into src/client/build-info.ts by Bazel's
// build_info rule from the stable-status file; rollup performs no env reads or
// token substitution. The manifest Version and the plugin's self-reported
// version therefore come from the same status values.
export default {
  input: "src/plugin.ts",
  output: {
    file: `${sdPlugin}/bin/plugin.js`,
    format: "esm",
    sourcemap: true,
  },
  plugins: [
    typescript({ tsconfig: "./tsconfig.json" }),
    nodeResolve({ browser: false, exportConditions: ["node"] }),
    commonjs(),
  ],
};
