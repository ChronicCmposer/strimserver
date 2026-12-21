package main

import (
	"strings"
	"testing"
)

func TestConvertGitFormatPatch(t *testing.T) {
	input := `From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001
From: Example <example@example.com>
Subject: [PATCH] example

diff --git a/linux-user/foo.c b/linux-user/foo.c
index 1111111111..2222222222 100644
--- a/linux-user/foo.c
+++ b/linux-user/foo.c
@@ -1,2 +1,2 @@
-int a;
+int b;
 int c;
-- 
2.39.3
`
	gotRaw, err := convertGitFormatPatch([]byte(input))
	if err != nil {
		t.Fatalf("convertGitFormatPatch: %v", err)
	}
	got := string(gotRaw)
	want := "diff --git a/linux-user/foo.c b/linux-user/foo.c\n" +
		"index 1111111111..2222222222 100644\n" +
		"--- a/linux-user/foo.c\n" +
		"+++ b/linux-user/foo.c\n" +
		"@@ -1,2 +1,2 @@\n" +
		"-int a;\n" +
		"+int b;\n" +
		" int c;\n"
	if got != want {
		t.Fatalf("converted patch =\n%s\nwant\n%s", got, want)
	}
	if strings.Contains(got, "From:") || strings.Contains(got, "Subject:") || strings.Contains(got, "2.39.3") {
		t.Fatalf("converted patch retained mail metadata:\n%s", got)
	}
}

func TestConvertRejectsNonDiff(t *testing.T) {
	if _, err := convertGitFormatPatch([]byte("not a patch\n")); err == nil {
		t.Fatal("expected error for non-diff input")
	}
}
