package main

import (
	"strings"
	"time"
)

const (
	DefaultMeshPort        = 24862
	InternalTokenHeader    = "X-Huma-Internal-Token"
	VerifiedNodeIDHeader   = "X-Huma-Ts-Node-Id"
	VerifiedHostHeader     = "X-Huma-Ts-Host"
	VerifiedIPHeader       = "X-Huma-Ts-Ip"
	VerifiedLoginHeader    = "X-Huma-Ts-Login"
	VerifiedUserIDHeader   = "X-Huma-Ts-User-Id"
	ProxyAuthUsername      = "huma"
	MinSecretLength        = 16
)

type InitConfig struct {
	StateDir         string `json:"stateDir"`
	Hostname         string `json:"hostname"`
	ControlURL       string `json:"controlUrl,omitempty"`
	AuthKey          string `json:"authKey,omitempty"`
	ControlToken     string `json:"controlToken"`
	ProxySecret      string `json:"proxySecret"`
	PeerBackendURL   string `json:"peerBackendUrl"`
	PeerBackendToken string `json:"peerBackendToken"`
	MeshPort         int    `json:"meshPort"`
	AllowPeerInbound bool   `json:"allowPeerInbound"`
	AutoUp           bool   `json:"autoUp"`
}

type ReadyMessage struct {
	Ready       bool   `json:"ready"`
	ControlAddr string `json:"controlAddr"`
	ProxyAddr   string `json:"proxyAddr"`
	MeshPort    int    `json:"meshPort"`
}

type UpRequest struct {
	Hostname         string `json:"hostname,omitempty"`
	ControlURL       string `json:"controlUrl,omitempty"`
	AuthKey          string `json:"authKey,omitempty"`
	AllowPeerInbound *bool  `json:"allowPeerInbound,omitempty"`
}

type ConfigUpdateRequest struct {
	AllowPeerInbound *bool `json:"allowPeerInbound,omitempty"`
}

type SelfNodeInfo struct {
	ID           string   `json:"id"`
	Hostname     string   `json:"hostname"`
	DNSName      string   `json:"dnsName"`
	TailscaleIPs []string `json:"tailscaleIps"`
	Online       bool     `json:"online"`
	TailnetName  string   `json:"tailnetName,omitempty"`
	LoginName    string   `json:"loginName,omitempty"`
	DisplayName  string   `json:"displayName,omitempty"`
	UserID       int64    `json:"userId"`
}

type PeerNodeInfo struct {
	ID               string   `json:"id"`
	Hostname         string   `json:"hostname"`
	DNSName          string   `json:"dnsName"`
	TailscaleIPs     []string `json:"tailscaleIps"`
	Online           bool     `json:"online"`
	SameUser         bool     `json:"sameUser"`
	OS               string   `json:"os,omitempty"`
	CurAddr          string   `json:"curAddr,omitempty"`
	Relay            string   `json:"relay,omitempty"`
	ConnectionKind   string   `json:"connectionKind"`
	LastSeen         string   `json:"lastSeen,omitempty"`
	IsHumaPeer       bool     `json:"isHumaPeer"`
	HumaDeviceID     string   `json:"humaDeviceId,omitempty"`
	HumaDeviceName   string   `json:"humaDeviceName,omitempty"`
	HumaVersion      string   `json:"humaVersion,omitempty"`
	HumaSessionCount *uint64  `json:"humaSessionCount,omitempty"`
	HumaHeadCount    *uint64  `json:"humaHeadCount,omitempty"`
	HumaLatestHlc    string   `json:"humaLatestHlc,omitempty"`
	LatencyMs        *int64   `json:"latencyMs,omitempty"`
	ProbeError       string   `json:"probeError,omitempty"`
}

type StatusResponse struct {
	BackendState     string         `json:"backendState"`
	AuthURL          string         `json:"authUrl,omitempty"`
	LastError        string         `json:"lastError,omitempty"`
	Hostname         string         `json:"hostname"`
	ControlURL       string         `json:"controlUrl,omitempty"`
	MeshPort         int            `json:"meshPort"`
	AllowPeerInbound bool           `json:"allowPeerInbound"`
	Health           []string       `json:"health,omitempty"`
	SelfNode         *SelfNodeInfo  `json:"selfNode,omitempty"`
	Peers            []PeerNodeInfo `json:"peers"`
}

type HumaHelloResponse struct {
	ProtocolVersion uint32 `json:"protocolVersion"`
	DeviceID        string `json:"deviceId"`
	DeviceName      string `json:"deviceName"`
	HumaVersion     string `json:"humaVersion"`
	SessionCount    uint64 `json:"sessionCount"`
	HeadCount       uint64 `json:"headCount"`
	LatestHlc       string `json:"latestHlc,omitempty"`
}

type peerProbeEntry struct {
	ProbedAt    time.Time
	IsHumaPeer  bool
	Hello       *HumaHelloResponse
	LatencyMs   int64
	ProbeError  string
}

func sanitizeHostname(raw string) string {
	trimmed := strings.TrimSpace(strings.ToLower(raw))
	var b strings.Builder
	lastDash := false
	for _, r := range trimmed {
		if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') {
			b.WriteRune(r)
			lastDash = false
		} else if !lastDash && b.Len() > 0 {
			b.WriteByte('-')
			lastDash = true
		}
		if b.Len() >= 48 {
			break
		}
	}
	out := strings.Trim(b.String(), "-")
	if out == "" {
		return "huma-device"
	}
	if !strings.HasPrefix(out, "huma-") && out != "huma" {
		if len(out) > 43 {
			out = strings.TrimRight(out[:43], "-")
		}
		out = "huma-" + out
	}
	return out
}

func trimDNSName(raw string) string {
	return strings.TrimSuffix(strings.TrimSpace(raw), ".")
}
