package main

import (
	"bufio"
	"crypto/tls"
	"errors"
	"log"
	"net"
	"os"
	"path/filepath"
	"sync"
	"time"
)

// bufferedConn wraps a net.Conn with a bufio.Reader so peeked bytes are replayed transparently.
type bufferedConn struct {
	net.Conn
	r *bufio.Reader
}

func (c *bufferedConn) Read(p []byte) (int, error) {
	return c.r.Read(p)
}

// dynamicCertCache loads cert.pem + key.pem on demand and reloads automatically when mtime changes.
type dynamicCertCache struct {
	certPath string
	keyPath  string

	mu        sync.Mutex
	cert      *tls.Certificate
	certMtime time.Time
	keyMtime  time.Time
}

func newDynamicCertCache(certPath, keyPath string) *dynamicCertCache {
	return &dynamicCertCache{
		certPath: certPath,
		keyPath:  keyPath,
	}
}

func (d *dynamicCertCache) getCertificate(_ *tls.ClientHelloInfo) (*tls.Certificate, error) {
	ci, err := os.Stat(d.certPath)
	if err != nil {
		return nil, err
	}
	ki, err := os.Stat(d.keyPath)
	if err != nil {
		return nil, err
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.cert != nil && ci.ModTime().Equal(d.certMtime) && ki.ModTime().Equal(d.keyMtime) {
		return d.cert, nil
	}
	pair, err := tls.LoadX509KeyPair(d.certPath, d.keyPath)
	if err != nil {
		return nil, err
	}
	d.cert = &pair
	d.certMtime = ci.ModTime()
	d.keyMtime = ki.ModTime()
	return d.cert, nil
}

// dualProtoListener accepts both plain HTTP and TLS/HTTPS connections on the same TCP listener
// by peeking the first byte (0x16 = TLS ClientHello handshake record).
type dualProtoListener struct {
	inner     net.Listener
	tlsConfig *tls.Config
	conns     chan net.Conn
	done      chan struct{}
	closeOnce sync.Once
}

func newDualProtoListener(inner net.Listener, certPath, keyPath string) *dualProtoListener {
	cache := newDynamicCertCache(certPath, keyPath)
	tlsCfg := &tls.Config{
		MinVersion:     tls.VersionTLS12,
		GetCertificate: cache.getCertificate,
		NextProtos:     []string{"http/1.1"},
	}
	l := &dualProtoListener{
		inner:     inner,
		tlsConfig: tlsCfg,
		conns:     make(chan net.Conn, 64),
		done:      make(chan struct{}),
	}
	go l.acceptLoop()
	return l
}

func (l *dualProtoListener) acceptLoop() {
	for {
		raw, err := l.inner.Accept()
		if err != nil {
			select {
			case <-l.done:
				return
			default:
			}
			if errors.Is(err, net.ErrClosed) {
				return
			}
			log.Printf("dual-proto accept error: %v", err)
			return
		}
		go l.sniff(raw)
	}
}

func (l *dualProtoListener) sniff(raw net.Conn) {
	_ = raw.SetReadDeadline(time.Now().Add(5 * time.Second))
	br := bufio.NewReaderSize(raw, 64)
	first, err := br.Peek(1)
	_ = raw.SetReadDeadline(time.Time{})
	if err != nil {
		_ = raw.Close()
		return
	}
	bc := &bufferedConn{Conn: raw, r: br}
	var out net.Conn = bc
	if len(first) == 1 && first[0] == 0x16 {
		out = tls.Server(bc, l.tlsConfig)
	}
	select {
	case l.conns <- out:
	case <-l.done:
		_ = out.Close()
	}
}

func (l *dualProtoListener) Accept() (net.Conn, error) {
	select {
	case c := <-l.conns:
		return c, nil
	case <-l.done:
		return nil, net.ErrClosed
	}
}

func (l *dualProtoListener) Close() error {
	var err error
	l.closeOnce.Do(func() {
		close(l.done)
		err = l.inner.Close()
		for {
			select {
			case c := <-l.conns:
				_ = c.Close()
			default:
				return
			}
		}
	})
	return err
}

func (l *dualProtoListener) Addr() net.Addr {
	return l.inner.Addr()
}

func resolveTLSPairPaths(webVarDir string) (string, string) {
	if webVarDir == "" {
		return "", ""
	}
	return filepath.Join(webVarDir, "cert.pem"), filepath.Join(webVarDir, "key.pem")
}
