package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"io"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func writeSelfSignedPair(t *testing.T, dir string) (string, string) {
	t.Helper()
	priv, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: "127.0.0.1"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageKeyEncipherment | x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		IPAddresses:  []net.IP{net.ParseIP("127.0.0.1")},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		t.Fatal(err)
	}
	keyDER, err := x509.MarshalECPrivateKey(priv)
	if err != nil {
		t.Fatal(err)
	}
	certPath := filepath.Join(dir, "cert.pem")
	keyPath := filepath.Join(dir, "key.pem")
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyPEM := pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER})
	if err := os.WriteFile(certPath, certPEM, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(keyPath, keyPEM, 0o600); err != nil {
		t.Fatal(err)
	}
	return certPath, keyPath
}

func TestDualProtoHTTPAndHTTPSOnSamePort(t *testing.T) {
	certPath, keyPath := writeSelfSignedPair(t, t.TempDir())
	rawLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	dualLn := newDualProtoListener(rawLn, certPath, keyPath)
	defer dualLn.Close()

	srv := &http.Server{
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.URL.Path == "/ws-check" {
				if _, ok := w.(http.Hijacker); !ok {
					http.Error(w, "no hijacker", http.StatusInternalServerError)
					return
				}
				_, _ = w.Write([]byte("hijack-ok"))
				return
			}
			proto := "http"
			if r.TLS != nil {
				proto = "https"
			}
			_, _ = w.Write([]byte("proto=" + proto))
		}),
	}
	go func() { _ = srv.Serve(dualLn) }()
	defer srv.Close()

	addr := rawLn.Addr().String()

	// Plain HTTP
	resp, err := http.Get("http://" + addr + "/")
	if err != nil {
		t.Fatalf("HTTP GET failed: %v", err)
	}
	body, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if string(body) != "proto=http" {
		t.Fatalf("HTTP got %q, want proto=http", string(body))
	}

	// HTTPS on the EXACT same port
	tlsClient := &http.Client{
		Transport: &http.Transport{
			TLSClientConfig: &tls.Config{InsecureSkipVerify: true},
		},
	}
	resp2, err := tlsClient.Get("https://" + addr + "/")
	if err != nil {
		t.Fatalf("HTTPS GET failed: %v", err)
	}
	body2, _ := io.ReadAll(resp2.Body)
	_ = resp2.Body.Close()
	if string(body2) != "proto=https" {
		t.Fatalf("HTTPS got %q, want proto=https", string(body2))
	}

	// Hijacker available over HTTPS (for wss:// WebSocket upgrades)
	resp3, err := tlsClient.Get("https://" + addr + "/ws-check")
	if err != nil {
		t.Fatalf("HTTPS ws-check failed: %v", err)
	}
	body3, _ := io.ReadAll(resp3.Body)
	_ = resp3.Body.Close()
	if !strings.Contains(string(body3), "hijack-ok") {
		t.Fatalf("HTTPS Hijacker check got %q", string(body3))
	}
}
