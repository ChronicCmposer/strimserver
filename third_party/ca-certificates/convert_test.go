package main

import (
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"fmt"
	"math/big"
	"strings"
	"testing"
	"time"
)

// fixtureEntry describes one certificate/trust pair for the generated
// certdata.txt fixture.
type fixtureEntry struct {
	label               string
	der                 []byte
	issuer              []byte
	serial              []byte
	serverAuth          string
	emailProtection     string
	serverDistrustAfter bool
}

func TestConvertTrustFilter(t *testing.T) {
	trusted, err := makeCertificate("Trusted Root CA", true)
	if err != nil {
		t.Fatalf("make trusted certificate: %v", err)
	}
	distrusted, err := makeCertificate("Explicitly Distrusted Root CA", true)
	if err != nil {
		t.Fatalf("make distrusted certificate: %v", err)
	}
	emailOnly, err := makeCertificate("Email Only Root CA", true)
	if err != nil {
		t.Fatalf("make email-only certificate: %v", err)
	}
	leaf, err := makeCertificate("Leaf Certificate", false)
	if err != nil {
		t.Fatalf("make leaf certificate: %v", err)
	}
	serverDistrusted, err := makeCertificate("Server Distrust After Root CA", true)
	if err != nil {
		t.Fatalf("make server-distrust-after certificate: %v", err)
	}

	fixture := buildCertdata([]fixtureEntry{
		{
			label:           trusted.label,
			der:             trusted.der,
			issuer:          trusted.issuer,
			serial:          trusted.serial,
			serverAuth:      "CKT_NSS_TRUSTED_DELEGATOR",
			emailProtection: "CKT_NSS_TRUSTED_DELEGATOR",
		},
		{
			label:           distrusted.label,
			der:             distrusted.der,
			issuer:          distrusted.issuer,
			serial:          distrusted.serial,
			serverAuth:      "CKT_NSS_NOT_TRUSTED",
			emailProtection: "CKT_NSS_NOT_TRUSTED",
		},
		{
			label:           emailOnly.label,
			der:             emailOnly.der,
			issuer:          emailOnly.issuer,
			serial:          emailOnly.serial,
			serverAuth:      "CKT_NSS_MUST_VERIFY_TRUST",
			emailProtection: "CKT_NSS_TRUSTED_DELEGATOR",
		},
		{
			label:           leaf.label,
			der:             leaf.der,
			issuer:          leaf.issuer,
			serial:          leaf.serial,
			serverAuth:      "CKT_NSS_TRUSTED_DELEGATOR",
			emailProtection: "CKT_NSS_MUST_VERIFY_TRUST",
		},
		{
			label:               serverDistrusted.label,
			der:                 serverDistrusted.der,
			issuer:              serverDistrusted.issuer,
			serial:              serverDistrusted.serial,
			serverAuth:          "CKT_NSS_TRUSTED_DELEGATOR",
			emailProtection:     "CKT_NSS_TRUSTED_DELEGATOR",
			serverDistrustAfter: true,
		},
	})

	bundle, err := Convert([]byte(fixture))
	if err != nil {
		t.Fatalf("Convert: %v", err)
	}

	subjects := parsePEMSubjects(t, bundle)
	if len(subjects) != 1 {
		t.Fatalf("expected exactly one included certificate, got %d: %v", len(subjects), subjects)
	}
	if subjects[0] != "Trusted Root CA" {
		t.Fatalf("expected trusted root included, got %q", subjects[0])
	}

	if !bytes.HasPrefix(bundle, []byte("-----BEGIN CERTIFICATE-----\n")) {
		t.Fatalf("bundle does not start with a PEM header:\n%s", bundle)
	}
	if !bytes.HasSuffix(bundle, []byte("-----END CERTIFICATE-----\n")) {
		t.Fatalf("bundle does not end with a PEM footer")
	}
}

func TestConvertRejectsDataBeforeBeginData(t *testing.T) {
	_, err := Convert([]byte("CKA_CLASS CK_OBJECT_CLASS CKO_CERTIFICATE\n"))
	if err == nil {
		t.Fatalf("expected an error for input without BEGINDATA")
	}
}

type madeCertificate struct {
	label  string
	der    []byte
	issuer []byte
	serial []byte
}

// makeCertificate creates a self-signed certificate for the fixture and returns
// the raw issuer/serial bytes shared by its certificate and trust objects.
func makeCertificate(label string, isCA bool) (madeCertificate, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return madeCertificate{}, err
	}
	template := &x509.Certificate{
		SerialNumber:          big.NewInt(int64(len(label)*7 + 1)),
		Subject:               pkix.Name{CommonName: label},
		NotBefore:             time.Date(2024, time.January, 1, 0, 0, 0, 0, time.UTC),
		NotAfter:              time.Date(2034, time.January, 1, 0, 0, 0, 0, time.UTC),
		IsCA:                  isCA,
		BasicConstraintsValid: true,
		KeyUsage:              x509.KeyUsageCertSign | x509.KeyUsageDigitalSignature,
	}
	der, err := x509.CreateCertificate(rand.Reader, template, template, &key.PublicKey, key)
	if err != nil {
		return madeCertificate{}, err
	}
	parsed, err := x509.ParseCertificate(der)
	if err != nil {
		return madeCertificate{}, err
	}
	return madeCertificate{
		label:  label,
		der:    der,
		issuer: parsed.RawIssuer,
		serial: parsed.SerialNumber.Bytes(),
	}, nil
}

// buildCertdata renders fixture entries into the NSS certdata.txt text format.
func buildCertdata(entries []fixtureEntry) string {
	var b strings.Builder
	b.WriteString("# fixture certdata.txt\nBEGINDATA\n")
	b.WriteString("CKA_CLASS CK_OBJECT_CLASS CKO_NSS_BUILTIN_ROOT_LIST\n")
	b.WriteString("CKA_LABEL UTF8 \"Fixture Roots\"\n")

	for _, entry := range entries {
		fmt.Fprintf(&b, "\nCKA_CLASS CK_OBJECT_CLASS CKO_CERTIFICATE\n")
		fmt.Fprintf(&b, "CKA_LABEL UTF8 %q\n", entry.label)
		writeOctalAttribute(&b, "CKA_ISSUER", entry.issuer)
		writeOctalAttribute(&b, "CKA_SERIAL_NUMBER", entry.serial)
		writeOctalAttribute(&b, "CKA_VALUE", entry.der)
		if entry.serverDistrustAfter {
			writeOctalAttribute(&b, "CKA_NSS_SERVER_DISTRUST_AFTER", []byte("20241130235959Z"))
		}

		fmt.Fprintf(&b, "CKA_CLASS CK_OBJECT_CLASS CKO_NSS_TRUST\n")
		fmt.Fprintf(&b, "CKA_LABEL UTF8 %q\n", entry.label)
		writeOctalAttribute(&b, "CKA_ISSUER", entry.issuer)
		writeOctalAttribute(&b, "CKA_SERIAL_NUMBER", entry.serial)
		fmt.Fprintf(&b, "CKA_TRUST_SERVER_AUTH CK_TRUST %s\n", entry.serverAuth)
		fmt.Fprintf(&b, "CKA_TRUST_EMAIL_PROTECTION CK_TRUST %s\n", entry.emailProtection)
	}
	return b.String()
}

func writeOctalAttribute(b *strings.Builder, name string, value []byte) {
	fmt.Fprintf(b, "%s MULTILINE_OCTAL\n", name)
	for i, octet := range value {
		if i > 0 && i%16 == 0 {
			b.WriteString("\n")
		}
		fmt.Fprintf(b, "\\%03o", octet)
	}
	b.WriteString("\nEND\n")
}

func parsePEMSubjects(t *testing.T, bundle []byte) []string {
	t.Helper()
	var subjects []string
	rest := bundle
	for {
		block, remaining := pem.Decode(rest)
		if block == nil {
			break
		}
		if block.Type != "CERTIFICATE" {
			t.Fatalf("unexpected PEM block type %q", block.Type)
		}
		cert, err := x509.ParseCertificate(block.Bytes)
		if err != nil {
			t.Fatalf("parse included certificate: %v", err)
		}
		subjects = append(subjects, cert.Subject.CommonName)
		rest = remaining
	}
	return subjects
}
