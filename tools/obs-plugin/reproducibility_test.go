package main

import (
	"bytes"
	"testing"
)

func TestPluginBundleIsReproducible(t *testing.T) {
	inputs := testInputs(t)
	first := verifyPluginBinary(t, inputs[0])
	second := verifyPluginBinary(t, inputs[1])
	if !bytes.Equal(first, second) {
		t.Fatal("independent plugin link outputs differ")
	}
}
