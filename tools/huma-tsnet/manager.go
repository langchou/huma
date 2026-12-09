package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
)

// Manager owns the lifecycle of the embedded userspace tsnet.Server, the
// IPN bus watcher (tracking NeedsLogin AuthURL & Running state), the tsnet
// inbound peer listener, and cached peer Huma probes.
type Manager struct {
	stateDir         string
	peerBackendURL   string
	peerBackendToken string
	meshPort         int

	mu               sync.RWMutex
	hostname         string
	controlURL       string
	authKey          string
	allowPeerInbound atomic.Bool

	srv          *tsnet.Server
	lc           *local.Client
	watchCancel  context.CancelFunc
	peerListener net.Listener
	peerHTTP     *http.Server
	generation   uint64

	backendState string
	authURL      string
	lastError    string
	selfUserID   tailcfg.UserID
	loginPrompted bool

	probeMu    sync.RWMutex
	probeCache map[string]peerProbeEntry
}

func NewManager(cfg InitConfig) *Manager {
	meshPort := cfg.MeshPort
	if meshPort <= 0 || meshPort > 65535 {
		meshPort = DefaultMeshPort
	}
	m := &Manager{
		stateDir:         cfg.StateDir,
		peerBackendURL:   cfg.PeerBackendURL,
		peerBackendToken: cfg.PeerBackendToken,
		meshPort:         meshPort,
		hostname:         sanitizeHostname(cfg.Hostname),
		controlURL:       strings.TrimSpace(cfg.ControlURL),
		authKey:          strings.TrimSpace(cfg.AuthKey),
		backendState:     "Stopped",
		probeCache:       make(map[string]peerProbeEntry),
	}
	m.allowPeerInbound.Store(cfg.AllowPeerInbound)
	return m
}

func (m *Manager) AllowPeerInbound() bool {
	return m.allowPeerInbound.Load()
}

func (m *Manager) SetAllowPeerInbound(allow bool) {
	m.allowPeerInbound.Store(allow)
}

func (m *Manager) DialContext(ctx context.Context, network, addr string) (net.Conn, error) {
	m.mu.RLock()
	srv := m.srv
	m.mu.RUnlock()
	if srv == nil {
		return nil, errors.New("tailscale node is not connected")
	}
	return srv.Dial(ctx, network, addr)
}

func (m *Manager) Up(ctx context.Context, req UpRequest) (StatusResponse, error) {
	m.mu.Lock()
	if strings.TrimSpace(req.Hostname) != "" {
		m.hostname = sanitizeHostname(req.Hostname)
	}
	if req.ControlURL != "" || m.srv == nil {
		// Allow explicitly updating or clearing control URL when starting fresh.
		if req.ControlURL != "" {
			m.controlURL = strings.TrimSpace(req.ControlURL)
		}
	}
	if strings.TrimSpace(req.AuthKey) != "" {
		m.authKey = strings.TrimSpace(req.AuthKey)
	}
	if req.AllowPeerInbound != nil {
		m.allowPeerInbound.Store(*req.AllowPeerInbound)
	}

	// If already running with identical settings, just nudge login if needed and return status.
	if m.srv != nil && m.lc != nil {
		lc := m.lc
		needLogin := m.backendState == "NeedsLogin" && m.authURL == "" && m.authKey == ""
		m.mu.Unlock()
		if needLogin {
			_ = lc.StartLoginInteractive(ctx)
		}
		return m.Status(ctx), nil
	}

	if err := os.MkdirAll(m.stateDir, 0o700); err != nil {
		m.lastError = err.Error()
		m.backendState = "Error"
		m.mu.Unlock()
		return StatusResponse{}, fmt.Errorf("create tailscale state dir: %w", err)
	}

	m.generation++
	gen := m.generation
	m.backendState = "Starting"
	m.authURL = ""
	m.lastError = ""
	m.loginPrompted = false

	srv := &tsnet.Server{
		Dir:        m.stateDir,
		Hostname:   m.hostname,
		ControlURL: m.controlURL,
		AuthKey:    m.authKey,
		Logf:       func(string, ...any) {},
		UserLogf:   func(string, ...any) {},
	}

	if err := srv.Start(); err != nil {
		_ = srv.Close()
		m.lastError = err.Error()
		m.backendState = "Error"
		m.mu.Unlock()
		return StatusResponse{}, fmt.Errorf("start tsnet server: %w", err)
	}

	lc, err := srv.LocalClient()
	if err != nil {
		_ = srv.Close()
		m.lastError = err.Error()
		m.backendState = "Error"
		m.mu.Unlock()
		return StatusResponse{}, fmt.Errorf("init tsnet local client: %w", err)
	}

	watchCtx, watchCancel := context.WithCancel(context.Background())
	m.srv = srv
	m.lc = lc
	m.watchCancel = watchCancel
	m.mu.Unlock()

	go m.watchLoop(watchCtx, gen, srv, lc)

	// Give IPN bus a brief window (up to 1.5s) to emit either Running or NeedsLogin+AuthURL
	// so the very first /v1/up response is immediately actionable for the UI.
	deadline := time.Now().Add(1500 * time.Millisecond)
	for time.Now().Before(deadline) {
		m.mu.RLock()
		state := m.backendState
		authURL := m.authURL
		m.mu.RUnlock()
		if state == "Running" || (state == "NeedsLogin" && authURL != "") || state == "NeedsMachineAuth" {
			break
		}
		select {
		case <-ctx.Done():
			return m.Status(context.Background()), nil
		case <-time.After(100 * time.Millisecond):
		}
	}

	return m.Status(ctx), nil
}

func (m *Manager) watchLoop(ctx context.Context, gen uint64, srv *tsnet.Server, lc *local.Client) {
	watcher, err := lc.WatchIPNBus(ctx, ipn.NotifyInitialState)
	if err != nil {
		m.mu.Lock()
		if m.generation == gen {
			m.lastError = err.Error()
			if m.backendState == "Starting" {
				m.backendState = "Error"
			}
		}
		m.mu.Unlock()
		return
	}
	defer watcher.Close()

	for {
		n, err := watcher.Next()
		if err != nil {
			return
		}
		m.handleNotify(ctx, gen, srv, lc, n)
	}
}

func (m *Manager) handleNotify(
	ctx context.Context,
	gen uint64,
	srv *tsnet.Server,
	lc *local.Client,
	n ipn.Notify,
) {
	var shouldTriggerLogin bool
	var shouldStartInbound bool

	m.mu.Lock()
	if m.generation != gen {
		m.mu.Unlock()
		return
	}

	if n.ErrMessage != nil && strings.TrimSpace(*n.ErrMessage) != "" {
		m.lastError = strings.TrimSpace(*n.ErrMessage)
	}
	if n.BrowseToURL != nil && strings.TrimSpace(*n.BrowseToURL) != "" {
		m.authURL = strings.TrimSpace(*n.BrowseToURL)
		m.backendState = "NeedsLogin"
	}
	if n.State != nil {
		stateStr := n.State.String()
		if stateStr != "" {
			m.backendState = stateStr
		}
		switch *n.State {
		case ipn.Running:
			m.authURL = ""
			m.lastError = ""
			if m.peerListener == nil {
				shouldStartInbound = true
			}
		case ipn.NeedsLogin:
			if m.authURL == "" && m.authKey == "" && !m.loginPrompted {
				m.loginPrompted = true
				shouldTriggerLogin = true
			}
		}
	}
	m.mu.Unlock()

	if shouldTriggerLogin {
		go func() {
			loginCtx, cancel := context.WithTimeout(ctx, 10*time.Second)
			defer cancel()
			_ = lc.StartLoginInteractive(loginCtx)
		}()
	}

	if shouldStartInbound {
		go m.ensurePeerListener(gen, srv, lc)
	}
}

func (m *Manager) ensurePeerListener(gen uint64, srv *tsnet.Server, lc *local.Client) {
	if strings.TrimSpace(m.peerBackendURL) == "" {
		return
	}

	m.mu.Lock()
	if m.generation != gen || m.peerListener != nil {
		m.mu.Unlock()
		return
	}
	meshPort := m.meshPort
	m.mu.Unlock()

	ln, err := srv.Listen("tcp", fmt.Sprintf(":%d", meshPort))
	if err != nil {
		m.mu.Lock()
		if m.generation == gen {
			m.lastError = "peer listener failed: " + err.Error()
		}
		m.mu.Unlock()
		return
	}

	handler, err := NewPeerRelayHandler(
		m.peerBackendURL,
		m.peerBackendToken,
		m.AllowPeerInbound,
		func(ctx context.Context, remoteAddr string) (*PeerIdentity, int64, error) {
			return m.resolvePeerIdentity(ctx, lc, remoteAddr)
		},
	)
	if err != nil {
		_ = ln.Close()
		return
	}

	httpSrv := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 15 * time.Second,
	}

	m.mu.Lock()
	if m.generation != gen || m.peerListener != nil {
		m.mu.Unlock()
		_ = ln.Close()
		return
	}
	m.peerListener = ln
	m.peerHTTP = httpSrv
	m.mu.Unlock()

	_ = httpSrv.Serve(ln)
}

func (m *Manager) resolvePeerIdentity(
	ctx context.Context,
	lc *local.Client,
	remoteAddr string,
) (*PeerIdentity, int64, error) {
	selfUID := m.currentSelfUserID(ctx, lc)
	if selfUID == 0 {
		return nil, 0, errors.New("self tailscale user id unavailable")
	}

	who, err := lc.WhoIs(ctx, remoteAddr)
	if err != nil || who == nil || who.Node == nil {
		if err == nil {
			err = errors.New("empty WhoIs response")
		}
		return nil, 0, err
	}

	loginName := ""
	if who.UserProfile != nil {
		loginName = who.UserProfile.LoginName
	}

	return &PeerIdentity{
		NodeID:    string(who.Node.StableID),
		Hostname:  who.Node.ComputedName,
		IP:        extractRemoteIP(remoteAddr),
		LoginName: loginName,
		UserID:    int64(who.Node.User),
	}, int64(selfUID), nil
}

func (m *Manager) currentSelfUserID(ctx context.Context, lc *local.Client) tailcfg.UserID {
	m.mu.RLock()
	cached := m.selfUserID
	m.mu.RUnlock()
	if cached != 0 {
		return cached
	}

	st, err := lc.StatusWithoutPeers(ctx)
	if err != nil || st == nil || st.Self == nil {
		return 0
	}
	if st.Self.UserID != 0 {
		m.mu.Lock()
		m.selfUserID = st.Self.UserID
		m.mu.Unlock()
	}
	return st.Self.UserID
}

func (m *Manager) Down() {
	m.mu.Lock()
	m.generation++
	cancel := m.watchCancel
	peerHTTP := m.peerHTTP
	peerLn := m.peerListener
	srv := m.srv

	m.watchCancel = nil
	m.peerHTTP = nil
	m.peerListener = nil
	m.srv = nil
	m.lc = nil
	m.backendState = "Stopped"
	m.authURL = ""
	m.selfUserID = 0
	m.loginPrompted = false
	m.mu.Unlock()

	if cancel != nil {
		cancel()
	}
	if peerHTTP != nil {
		shutCtx, shutCancel := context.WithTimeout(context.Background(), 2*time.Second)
		_ = peerHTTP.Shutdown(shutCtx)
		shutCancel()
	}
	if peerLn != nil {
		_ = peerLn.Close()
	}
	if srv != nil {
		_ = srv.Close()
	}
}

func (m *Manager) Logout(ctx context.Context) error {
	m.mu.RLock()
	lc := m.lc
	m.mu.RUnlock()

	if lc != nil {
		logoutCtx, cancel := context.WithTimeout(ctx, 8*time.Second)
		_ = lc.Logout(logoutCtx)
		cancel()
	}

	m.Down()

	m.probeMu.Lock()
	m.probeCache = make(map[string]peerProbeEntry)
	m.probeMu.Unlock()

	// Wipe persisted tsnet node state so the next connect starts fresh.
	if entries, err := os.ReadDir(m.stateDir); err == nil {
		for _, entry := range entries {
			_ = os.RemoveAll(filepath.Join(m.stateDir, entry.Name()))
		}
	}

	m.mu.Lock()
	m.authKey = ""
	m.lastError = ""
	m.mu.Unlock()
	return nil
}

func (m *Manager) Status(ctx context.Context) StatusResponse {
	m.mu.RLock()
	lc := m.lc
	resp := StatusResponse{
		BackendState:     m.backendState,
		AuthURL:          m.authURL,
		LastError:        m.lastError,
		Hostname:         m.hostname,
		ControlURL:       m.controlURL,
		MeshPort:         m.meshPort,
		AllowPeerInbound: m.allowPeerInbound.Load(),
		Peers:            []PeerNodeInfo{},
	}
	m.mu.RUnlock()

	if lc == nil {
		return resp
	}

	statusCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	st, err := lc.Status(statusCtx)
	cancel()
	if err != nil || st == nil {
		return resp
	}

	if st.BackendState != "" {
		resp.BackendState = st.BackendState
	}
	if st.AuthURL != "" {
		resp.AuthURL = st.AuthURL
	}
	if resp.BackendState == "Running" {
		resp.AuthURL = ""
	}
	if len(st.Health) > 0 {
		resp.Health = append([]string(nil), st.Health...)
	}

	var selfUserID tailcfg.UserID
	if st.Self != nil {
		selfUserID = st.Self.UserID
		if selfUserID != 0 {
			m.mu.Lock()
			m.selfUserID = selfUserID
			m.mu.Unlock()
		}
		tailnetName := ""
		if st.CurrentTailnet != nil {
			tailnetName = st.CurrentTailnet.Name
		}
		loginName := ""
		displayName := ""
		if profile, ok := st.User[st.Self.UserID]; ok {
			loginName = profile.LoginName
			displayName = profile.DisplayName
		}
		resp.SelfNode = &SelfNodeInfo{
			ID:           string(st.Self.ID),
			Hostname:     st.Self.HostName,
			DNSName:      trimDNSName(st.Self.DNSName),
			TailscaleIPs: formatIPs(st.Self.TailscaleIPs),
			Online:       st.Self.Online || resp.BackendState == "Running",
			TailnetName:  tailnetName,
			LoginName:    loginName,
			DisplayName:  displayName,
			UserID:       int64(st.Self.UserID),
		}
	}

	resp.Peers = m.buildPeerList(st, selfUserID)
	return resp
}

func (m *Manager) buildPeerList(st *ipnstate.Status, selfUserID tailcfg.UserID) []PeerNodeInfo {
	m.probeMu.RLock()
	defer m.probeMu.RUnlock()

	peers := make([]PeerNodeInfo, 0, len(st.Peer))
	for _, ps := range st.Peer {
		if ps == nil || ps.ShareeNode {
			continue
		}
		sameUser := selfUserID != 0 && ps.UserID == selfUserID
		connKind := "offline"
		if ps.Online {
			if strings.TrimSpace(ps.CurAddr) != "" {
				connKind = "direct"
			} else {
				connKind = "relay"
			}
		}

		info := PeerNodeInfo{
			ID:             string(ps.ID),
			Hostname:       ps.HostName,
			DNSName:        trimDNSName(ps.DNSName),
			TailscaleIPs:   formatIPs(ps.TailscaleIPs),
			Online:         ps.Online,
			SameUser:       sameUser,
			OS:             ps.OS,
			CurAddr:        ps.CurAddr,
			Relay:          ps.Relay,
			ConnectionKind: connKind,
		}
		if !ps.LastSeen.IsZero() {
			info.LastSeen = ps.LastSeen.UTC().Format(time.RFC3339)
		}

		if probe, ok := m.probeCache[info.ID]; ok {
			info.IsHumaPeer = probe.IsHumaPeer
			info.ProbeError = probe.ProbeError
			if probe.IsHumaPeer && probe.Hello != nil {
				info.HumaDeviceID = probe.Hello.DeviceID
				info.HumaDeviceName = probe.Hello.DeviceName
				info.HumaVersion = probe.Hello.HumaVersion
				sc := probe.Hello.SessionCount
				hc := probe.Hello.HeadCount
				lat := probe.LatencyMs
				info.HumaSessionCount = &sc
				info.HumaHeadCount = &hc
				info.HumaLatestHlc = probe.Hello.LatestHlc
				info.LatencyMs = &lat
			}
		} else if strings.HasPrefix(strings.ToLower(ps.HostName), "huma-") {
			// Optimistic hint before first active probe completes.
			info.IsHumaPeer = true
		}

		peers = append(peers, info)
	}

	sort.Slice(peers, func(i, j int) bool {
		if peers[i].IsHumaPeer != peers[j].IsHumaPeer {
			return peers[i].IsHumaPeer
		}
		if peers[i].Online != peers[j].Online {
			return peers[i].Online
		}
		return strings.ToLower(peers[i].Hostname) < strings.ToLower(peers[j].Hostname)
	})
	return peers
}

func (m *Manager) ProbePeers(ctx context.Context) StatusResponse {
	m.mu.RLock()
	srv := m.srv
	lc := m.lc
	meshPort := m.meshPort
	m.mu.RUnlock()

	if srv == nil || lc == nil {
		return m.Status(ctx)
	}

	statusCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	st, err := lc.Status(statusCtx)
	cancel()
	if err != nil || st == nil || st.Self == nil || st.BackendState != "Running" {
		return m.Status(ctx)
	}

	selfUserID := st.Self.UserID
	type probeTarget struct {
		id string
		ip string
	}
	var targets []probeTarget
	for _, ps := range st.Peer {
		if ps == nil || ps.ShareeNode || !ps.Online {
			continue
		}
		if selfUserID == 0 || ps.UserID != selfUserID {
			continue
		}
		ip := firstIPv4OrAny(ps.TailscaleIPs)
		if ip == "" {
			continue
		}
		targets = append(targets, probeTarget{id: string(ps.ID), ip: ip})
	}

	client := srv.HTTPClient()
	client.Timeout = 3 * time.Second

	var wg sync.WaitGroup
	sem := make(chan struct{}, 8)
	for _, t := range targets {
		wg.Add(1)
		sem <- struct{}{}
		go func(target probeTarget) {
			defer wg.Done()
			defer func() { <-sem }()
			entry := probeSinglePeer(ctx, client, target.ip, meshPort)
			m.probeMu.Lock()
			m.probeCache[target.id] = entry
			m.probeMu.Unlock()
		}(t)
	}
	wg.Wait()

	return m.Status(ctx)
}

func probeSinglePeer(ctx context.Context, client *http.Client, ip string, port int) peerProbeEntry {
	endpoint := fmt.Sprintf("http://%s/v1/huma/hello", net.JoinHostPort(ip, fmt.Sprintf("%d", port)))
	reqCtx, cancel := context.WithTimeout(ctx, 2500*time.Millisecond)
	defer cancel()

	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, endpoint, nil)
	if err != nil {
		return peerProbeEntry{ProbedAt: time.Now(), IsHumaPeer: false}
	}

	started := time.Now()
	resp, err := client.Do(req)
	latency := time.Since(started).Milliseconds()
	if err != nil {
		return peerProbeEntry{
			ProbedAt:   time.Now(),
			IsHumaPeer: false,
		}
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return peerProbeEntry{
			ProbedAt:   time.Now(),
			IsHumaPeer: false,
			ProbeError: fmt.Sprintf("HTTP %d", resp.StatusCode),
		}
	}

	body, err := io.ReadAll(io.LimitReader(resp.Body, 64*1024))
	if err != nil {
		return peerProbeEntry{ProbedAt: time.Now(), IsHumaPeer: false}
	}

	var hello HumaHelloResponse
	if err := json.Unmarshal(body, &hello); err != nil || strings.TrimSpace(hello.DeviceID) == "" {
		return peerProbeEntry{ProbedAt: time.Now(), IsHumaPeer: false}
	}

	return peerProbeEntry{
		ProbedAt:   time.Now(),
		IsHumaPeer: true,
		Hello:      &hello,
		LatencyMs:  latency,
	}
}

func formatIPs(addrs []netip.Addr) []string {
	out := make([]string, 0, len(addrs))
	for _, a := range addrs {
		if a.IsValid() {
			out = append(out, a.String())
		}
	}
	return out
}

func firstIPv4OrAny(addrs []netip.Addr) string {
	for _, a := range addrs {
		if a.IsValid() && a.Is4() {
			return a.String()
		}
	}
	for _, a := range addrs {
		if a.IsValid() {
			return a.String()
		}
	}
	return ""
}
