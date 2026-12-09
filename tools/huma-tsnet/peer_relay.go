package main

import (
	"context"
	"fmt"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"strconv"
	"strings"
)

type PeerIdentity struct {
	NodeID    string
	Hostname  string
	IP        string
	LoginName string
	UserID    int64
}

type WhoIsResolver func(ctx context.Context, remoteAddr string) (*PeerIdentity, int64, error)

// NewPeerRelayHandler builds the strict zero-trust reverse proxy listening exclusively
// on the tsnet WireGuard listener. Every request is authenticated via Tailscale WhoIs
// and rejected with 403 unless owned by the same Tailscale user account.
func NewPeerRelayHandler(
	backendURL string,
	backendToken string,
	allowInbound func() bool,
	resolveWhoIs WhoIsResolver,
) (http.Handler, error) {
	parsed, err := url.Parse(strings.TrimSpace(backendURL))
	if err != nil || parsed.Scheme == "" || parsed.Host == "" {
		return nil, fmt.Errorf("invalid peer backend URL %q", backendURL)
	}

	proxy := httputil.NewSingleHostReverseProxy(parsed)
	origDirector := proxy.Director
	proxy.Director = func(req *http.Request) {
		origDirector(req)
		req.Host = parsed.Host
	}
	proxy.ErrorHandler = func(w http.ResponseWriter, r *http.Request, proxyErr error) {
		http.Error(w, "huma peer backend unavailable: "+proxyErr.Error(), http.StatusBadGateway)
	}

	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if allowInbound != nil && !allowInbound() {
			http.Error(w, "peer inbound sync is disabled on this device", http.StatusForbidden)
			return
		}

		// Strip any client-supplied internal or identity headers before verification.
		stripTrustedPeerHeaders(r.Header)

		peer, selfUserID, err := resolveWhoIs(r.Context(), r.RemoteAddr)
		if err != nil || peer == nil {
			http.Error(w, "tailscale peer identity verification failed", http.StatusForbidden)
			return
		}
		if selfUserID == 0 || peer.UserID == 0 || peer.UserID != selfUserID {
			http.Error(w, "cross-account tailscale peer access denied", http.StatusForbidden)
			return
		}

		r.Header.Set(InternalTokenHeader, backendToken)
		r.Header.Set(VerifiedNodeIDHeader, peer.NodeID)
		r.Header.Set(VerifiedHostHeader, peer.Hostname)
		r.Header.Set(VerifiedIPHeader, peer.IP)
		r.Header.Set(VerifiedLoginHeader, peer.LoginName)
		r.Header.Set(VerifiedUserIDHeader, strconv.FormatInt(peer.UserID, 10))

		proxy.ServeHTTP(w, r)
	}), nil
}

func stripTrustedPeerHeaders(h http.Header) {
	h.Del(InternalTokenHeader)
	h.Del(VerifiedNodeIDHeader)
	h.Del(VerifiedHostHeader)
	h.Del(VerifiedIPHeader)
	h.Del(VerifiedLoginHeader)
	h.Del(VerifiedUserIDHeader)
}

func extractRemoteIP(remoteAddr string) string {
	host, _, err := net.SplitHostPort(strings.TrimSpace(remoteAddr))
	if err == nil && host != "" {
		return host
	}
	return strings.TrimSpace(remoteAddr)
}
