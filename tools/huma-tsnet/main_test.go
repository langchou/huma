package main

import (
	"bufio"
	"context"
	"encoding/base64"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

func TestSanitizeHostname(t *testing.T) {
	cases := map[string]string{
		"MacBook Pro (Work)": "huma-macbook-pro-work",
		"huma-macstudio":     "huma-macstudio",
		"   ":                "huma-device",
		"My_Dev__Box!":       "huma-my-dev-box",
	}
	for input, want := range cases {
		if got := sanitizeHostname(input); got != want {
			t.Fatalf("sanitizeHostname(%q) = %q, want %q", input, got, want)
		}
	}
}

func TestControlServerRequiresBearerAuth(t *testing.T) {
	mgr := NewManager(InitConfig{
		StateDir:         t.TempDir(),
		Hostname:         "test-box",
		ControlToken:     "0123456789abcdef0123456789abcdef",
		ProxySecret:      "fedcba9876543210fedcba9876543210",
		AllowPeerInbound: true,
	})
	ts := httptest.NewServer(NewControlServer("0123456789abcdef0123456789abcdef", mgr))
	defer ts.Close()

	// Missing auth -> 401
	resp, err := http.Get(ts.URL + "/v1/status")
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("expected 401 without token, got %d", resp.StatusCode)
	}

	// Valid auth -> 200 with Stopped status
	req, _ := http.NewRequest(http.MethodGet, ts.URL+"/v1/status", nil)
	req.Header.Set("Authorization", "Bearer 0123456789abcdef0123456789abcdef")
	resp, err = http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200 with valid token, got %d", resp.StatusCode)
	}
	var st StatusResponse
	if err := json.NewDecoder(resp.Body).Decode(&st); err != nil {
		t.Fatal(err)
	}
	if st.BackendState != "Stopped" || st.Hostname != "huma-test-box" {
		t.Fatalf("unexpected initial status: %+v", st)
	}
}

func TestPeerRelayEnforcesSameUserAndStripsSpoofedHeaders(t *testing.T) {
	const internalToken = "secret-backend-token-0123456789"
	var gotToken, gotNodeID, gotHost, gotLogin string
	backend := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotToken = r.Header.Get(InternalTokenHeader)
		gotNodeID = r.Header.Get(VerifiedNodeIDHeader)
		gotHost = r.Header.Get(VerifiedHostHeader)
		gotLogin = r.Header.Get(VerifiedLoginHeader)
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer backend.Close()

	allowInbound := true
	peerUserID := int64(42)
	selfUserID := int64(42)

	handler, err := NewPeerRelayHandler(
		backend.URL,
		internalToken,
		func() bool { return allowInbound },
		func(ctx context.Context, remoteAddr string) (*PeerIdentity, int64, error) {
			return &PeerIdentity{
				NodeID:    "node-stable-123",
				Hostname:  "huma-macstudio",
				IP:        "100.64.0.12",
				LoginName: "alice@example.com",
				UserID:    peerUserID,
			}, selfUserID, nil
		},
	)
	if err != nil {
		t.Fatal(err)
	}

	// Same user + spoofed headers stripped and replaced with verified headers
	req := httptest.NewRequest(http.MethodGet, "/v1/huma/hello", nil)
	req.RemoteAddr = "100.64.0.12:51234"
	req.Header.Set(InternalTokenHeader, "spoofed-token")
	req.Header.Set(VerifiedNodeIDHeader, "spoofed-node")
	rr := httptest.NewRecorder()
	handler.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 for same-user peer, got %d: %s", rr.Code, rr.Body.String())
	}
	if gotToken != internalToken || gotNodeID != "node-stable-123" || gotHost != "huma-macstudio" || gotLogin != "alice@example.com" {
		t.Fatalf("unexpected forwarded headers: token=%q node=%q host=%q login=%q", gotToken, gotNodeID, gotHost, gotLogin)
	}

	// Different Tailscale user -> 403 Forbidden
	peerUserID = 999
	rr2 := httptest.NewRecorder()
	handler.ServeHTTP(rr2, httptest.NewRequest(http.MethodGet, "/v1/huma/hello", nil))
	if rr2.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for cross-user peer, got %d", rr2.Code)
	}

	// Inbound disabled -> 403 Forbidden
	peerUserID = 42
	allowInbound = false
	rr3 := httptest.NewRecorder()
	handler.ServeHTTP(rr3, httptest.NewRequest(http.MethodGet, "/v1/huma/hello", nil))
	if rr3.Code != http.StatusForbidden {
		t.Fatalf("expected 403 when inbound disabled, got %d", rr3.Code)
	}
}

func TestTailnetProxyAuthAndForwarding(t *testing.T) {
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Proxy-Authorization") != "" {
			t.Errorf("proxy leaked Proxy-Authorization header upstream")
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte("hello-over-tailnet"))
	}))
	defer upstream.Close()

	const proxySecret = "proxy-secret-0123456789abcdef"
	proxySrv := httptest.NewServer(NewTailnetProxy(proxySecret, (&net.Dialer{}).DialContext))
	defer proxySrv.Close()

	// Unauthenticated request -> 407
	proxyURLNoAuth, _ := url.Parse(proxySrv.URL)
	clientNoAuth := &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(proxyURLNoAuth)}}
	resp, err := clientNoAuth.Get(upstream.URL + "/ping")
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusProxyAuthRequired {
		t.Fatalf("expected 407 without proxy auth, got %d", resp.StatusCode)
	}

	// Authenticated plain HTTP forward -> 200
	proxyURLAuth, _ := url.Parse(proxySrv.URL)
	proxyURLAuth.User = url.UserPassword(ProxyAuthUsername, proxySecret)
	clientAuth := &http.Client{Transport: &http.Transport{Proxy: http.ProxyURL(proxyURLAuth)}}
	resp, err = clientAuth.Get(upstream.URL + "/ping")
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK || string(body) != "hello-over-tailnet" {
		t.Fatalf("unexpected proxy forward result: %d %q", resp.StatusCode, string(body))
	}

	// Authenticated CONNECT tunnel test
	conn, err := net.Dial("tcp", proxyURLAuth.Host)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	upURL, _ := url.Parse(upstream.URL)
	authB64 := base64.StdEncoding.EncodeToString([]byte(ProxyAuthUsername + ":" + proxySecret))
	_, _ = io.WriteString(conn, "CONNECT "+upURL.Host+" HTTP/1.1\r\nHost: "+upURL.Host+"\r\nProxy-Authorization: Basic "+authB64+"\r\n\r\n")
	br := bufio.NewReader(conn)
	statusLine, err := br.ReadString('\n')
	if err != nil || !strings.Contains(statusLine, "200") {
		t.Fatalf("expected 200 CONNECT response, got %q err=%v", statusLine, err)
	}
	for {
		line, err := br.ReadString('\n')
		if err != nil || line == "\r\n" {
			break
		}
	}
	_, _ = io.WriteString(conn, "GET /tunnel HTTP/1.1\r\nHost: "+upURL.Host+"\r\nConnection: close\r\n\r\n")
	tunResp, err := http.ReadResponse(br, nil)
	if err != nil {
		t.Fatal(err)
	}
	tunBody, _ := io.ReadAll(tunResp.Body)
	tunResp.Body.Close()
	if tunResp.StatusCode != http.StatusOK || string(tunBody) != "hello-over-tailnet" {
		t.Fatalf("unexpected CONNECT tunnel result: %d %q", tunResp.StatusCode, string(tunBody))
	}
}
