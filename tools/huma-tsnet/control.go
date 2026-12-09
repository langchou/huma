package main

import (
	"crypto/subtle"
	"encoding/json"
	"io"
	"net/http"
	"strings"
)

type ControlServer struct {
	token   string
	manager *Manager
}

func NewControlServer(token string, manager *Manager) *ControlServer {
	return &ControlServer{
		token:   token,
		manager: manager,
	}
}

func (c *ControlServer) authenticate(r *http.Request) bool {
	auth := strings.TrimSpace(r.Header.Get("Authorization"))
	const prefix = "Bearer "
	if len(auth) <= len(prefix) || !strings.EqualFold(auth[:len(prefix)], prefix) {
		return false
	}
	got := strings.TrimSpace(auth[len(prefix):])
	return subtle.ConstantTimeCompare([]byte(got), []byte(c.token)) == 1
}

func (c *ControlServer) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if !c.authenticate(r) {
		writeJSONError(w, http.StatusUnauthorized, "unauthorized")
		return
	}

	switch {
	case r.Method == http.MethodGet && r.URL.Path == "/v1/health":
		writeJSON(w, http.StatusOK, map[string]any{"ok": true})

	case r.Method == http.MethodGet && r.URL.Path == "/v1/status":
		writeJSON(w, http.StatusOK, c.manager.Status(r.Context()))

	case r.Method == http.MethodPost && r.URL.Path == "/v1/up":
		var req UpRequest
		if r.Body != nil {
			body, _ := io.ReadAll(io.LimitReader(r.Body, 256*1024))
			if len(strings.TrimSpace(string(body))) > 0 {
				if err := json.Unmarshal(body, &req); err != nil {
					writeJSONError(w, http.StatusBadRequest, "invalid JSON body: "+err.Error())
					return
				}
			}
		}
		st, err := c.manager.Up(r.Context(), req)
		if err != nil {
			writeJSONError(w, http.StatusInternalServerError, err.Error())
			return
		}
		writeJSON(w, http.StatusOK, st)

	case r.Method == http.MethodPost && r.URL.Path == "/v1/down":
		c.manager.Down()
		writeJSON(w, http.StatusOK, c.manager.Status(r.Context()))

	case r.Method == http.MethodPost && r.URL.Path == "/v1/logout":
		if err := c.manager.Logout(r.Context()); err != nil {
			writeJSONError(w, http.StatusInternalServerError, err.Error())
			return
		}
		writeJSON(w, http.StatusOK, c.manager.Status(r.Context()))

	case r.Method == http.MethodPost && r.URL.Path == "/v1/probe-peers":
		writeJSON(w, http.StatusOK, c.manager.ProbePeers(r.Context()))

	case r.Method == http.MethodPost && r.URL.Path == "/v1/config":
		var req ConfigUpdateRequest
		if r.Body != nil {
			body, _ := io.ReadAll(io.LimitReader(r.Body, 64*1024))
			if len(strings.TrimSpace(string(body))) > 0 {
				if err := json.Unmarshal(body, &req); err != nil {
					writeJSONError(w, http.StatusBadRequest, "invalid JSON body: "+err.Error())
					return
				}
			}
		}
		if req.AllowPeerInbound != nil {
			c.manager.SetAllowPeerInbound(*req.AllowPeerInbound)
		}
		writeJSON(w, http.StatusOK, c.manager.Status(r.Context()))

	default:
		writeJSONError(w, http.StatusNotFound, "not found")
	}
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(payload)
}

func writeJSONError(w http.ResponseWriter, status int, message string) {
	writeJSON(w, status, map[string]any{
		"error": message,
	})
}
