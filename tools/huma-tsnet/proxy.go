package main

import (
	"context"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"io"
	"net"
	"net/http"
	"strings"
	"time"
)

type DialFunc func(ctx context.Context, network, addr string) (net.Conn, error)

// TailnetProxy exposes a loopback-only HTTP + HTTPS CONNECT forward proxy whose
// outbound connections dial through the embedded tsnet WireGuard stack.
type TailnetProxy struct {
	secret    string
	dial      DialFunc
	transport *http.Transport
}

func NewTailnetProxy(secret string, dial DialFunc) *TailnetProxy {
	tr := &http.Transport{
		DialContext:           dial,
		ForceAttemptHTTP2:     false,
		MaxIdleConns:          32,
		IdleConnTimeout:       60 * time.Second,
		ResponseHeaderTimeout: 60 * time.Second,
		ExpectContinueTimeout: 2 * time.Second,
	}
	return &TailnetProxy{
		secret:    secret,
		dial:      dial,
		transport: tr,
	}
}

func (p *TailnetProxy) authenticate(req *http.Request) bool {
	raw := strings.TrimSpace(req.Header.Get("Proxy-Authorization"))
	if raw == "" {
		return false
	}
	const prefix = "Basic "
	if len(raw) <= len(prefix) || !strings.EqualFold(raw[:len(prefix)], prefix) {
		return false
	}
	decoded, err := base64.StdEncoding.DecodeString(strings.TrimSpace(raw[len(prefix):]))
	if err != nil {
		return false
	}
	expected := ProxyAuthUsername + ":" + p.secret
	return subtle.ConstantTimeCompare(decoded, []byte(expected)) == 1
}

func (p *TailnetProxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if !p.authenticate(r) {
		w.Header().Set("Proxy-Authenticate", `Basic realm="huma-tsnet"`)
		http.Error(w, "proxy authentication required", http.StatusProxyAuthRequired)
		return
	}

	if r.Method == http.MethodConnect {
		p.handleConnect(w, r)
		return
	}
	p.handleHTTP(w, r)
}

func (p *TailnetProxy) handleConnect(w http.ResponseWriter, r *http.Request) {
	target := strings.TrimSpace(r.Host)
	if target == "" {
		http.Error(w, "missing CONNECT target", http.StatusBadRequest)
		return
	}
	if _, _, err := net.SplitHostPort(target); err != nil {
		target = net.JoinHostPort(target, "443")
	}

	dialCtx, cancel := context.WithTimeout(r.Context(), 20*time.Second)
	upstream, err := p.dial(dialCtx, "tcp", target)
	cancel()
	if err != nil {
		http.Error(w, "tailnet dial failed: "+err.Error(), http.StatusBadGateway)
		return
	}

	hijacker, ok := w.(http.Hijacker)
	if !ok {
		_ = upstream.Close()
		http.Error(w, "hijacking unsupported", http.StatusInternalServerError)
		return
	}

	clientConn, clientBuf, err := hijacker.Hijack()
	if err != nil {
		_ = upstream.Close()
		return
	}

	if _, err := clientConn.Write([]byte("HTTP/1.1 200 Connection Established\r\n\r\n")); err != nil {
		_ = upstream.Close()
		_ = clientConn.Close()
		return
	}

	done := make(chan struct{}, 2)
	go func() {
		defer func() { done <- struct{}{} }()
		if clientBuf != nil && clientBuf.Reader.Buffered() > 0 {
			_, _ = io.CopyN(upstream, clientBuf.Reader, int64(clientBuf.Reader.Buffered()))
		}
		_, _ = io.Copy(upstream, clientConn)
		if tc, ok := upstream.(interface{ CloseWrite() error }); ok {
			_ = tc.CloseWrite()
		}
	}()
	go func() {
		defer func() { done <- struct{}{} }()
		_, _ = io.Copy(clientConn, upstream)
		if tc, ok := clientConn.(interface{ CloseWrite() error }); ok {
			_ = tc.CloseWrite()
		}
	}()

	<-done
	_ = upstream.Close()
	_ = clientConn.Close()
	<-done
}

func (p *TailnetProxy) handleHTTP(w http.ResponseWriter, r *http.Request) {
	outReq := r.Clone(r.Context())
	outReq.RequestURI = ""
	if outReq.URL.Scheme == "" {
		outReq.URL.Scheme = "http"
	}
	if outReq.URL.Host == "" {
		outReq.URL.Host = r.Host
	}
	if outReq.URL.Host == "" {
		http.Error(w, "missing target host", http.StatusBadRequest)
		return
	}

	removeHopByHopHeaders(outReq.Header)
	outReq.Header.Del("Proxy-Authorization")

	resp, err := p.transport.RoundTrip(outReq)
	if err != nil {
		status := http.StatusBadGateway
		if errors.Is(err, context.Canceled) {
			status = 499
		}
		http.Error(w, "tailnet request failed: "+err.Error(), status)
		return
	}
	defer resp.Body.Close()

	removeHopByHopHeaders(resp.Header)
	copyHeader(w.Header(), resp.Header)
	w.WriteHeader(resp.StatusCode)
	_, _ = io.Copy(w, resp.Body)
}

func removeHopByHopHeaders(h http.Header) {
	if connHeader := h.Get("Connection"); connHeader != "" {
		for _, f := range strings.Split(connHeader, ",") {
			if name := strings.TrimSpace(f); name != "" {
				h.Del(name)
			}
		}
	}
	for _, k := range []string{
		"Connection",
		"Keep-Alive",
		"Proxy-Authenticate",
		"Proxy-Authorization",
		"Proxy-Connection",
		"Te",
		"Trailer",
		"Transfer-Encoding",
		"Upgrade",
	} {
		h.Del(k)
	}
}

func copyHeader(dst, src http.Header) {
	for k, vv := range src {
		for _, v := range vv {
			dst.Add(k, v)
		}
	}
}
