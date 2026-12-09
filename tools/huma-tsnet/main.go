package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"
)

func main() {
	if len(os.Args) > 1 && (os.Args[1] == "--version" || os.Args[1] == "-v") {
		fmt.Println("huma-tsnet 1.0.0")
		return
	}

	if err := run(); err != nil {
		fmt.Fprintf(os.Stderr, "huma-tsnet fatal: %v\n", err)
		os.Exit(1)
	}
}

func readInitConfig(r *bufio.Reader) (InitConfig, error) {
	line, err := r.ReadBytes('\n')
	if err != nil && !errors.Is(err, io.EOF) {
		return InitConfig{}, fmt.Errorf("read init config from stdin: %w", err)
	}
	trimmed := strings.TrimSpace(string(line))
	if trimmed == "" {
		return InitConfig{}, errors.New("empty init config on stdin")
	}
	var cfg InitConfig
	if err := json.Unmarshal([]byte(trimmed), &cfg); err != nil {
		return InitConfig{}, fmt.Errorf("parse init config JSON: %w", err)
	}
	if strings.TrimSpace(cfg.StateDir) == "" {
		return InitConfig{}, errors.New("stateDir is required")
	}
	if len(cfg.ControlToken) < MinSecretLength {
		return InitConfig{}, errors.New("controlToken must be at least 16 chars")
	}
	if len(cfg.ProxySecret) < MinSecretLength {
		return InitConfig{}, errors.New("proxySecret must be at least 16 chars")
	}
	if cfg.MeshPort <= 0 || cfg.MeshPort > 65535 {
		cfg.MeshPort = DefaultMeshPort
	}
	return cfg, nil
}

func run() error {
	stdinReader := bufio.NewReaderSize(os.Stdin, 256*1024)
	cfg, err := readInitConfig(stdinReader)
	if err != nil {
		return err
	}

	if err := os.MkdirAll(cfg.StateDir, 0o700); err != nil {
		return fmt.Errorf("create stateDir: %w", err)
	}

	manager := NewManager(cfg)

	controlLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return fmt.Errorf("listen control server: %w", err)
	}
	defer controlLn.Close()

	proxyLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return fmt.Errorf("listen proxy server: %w", err)
	}
	defer proxyLn.Close()

	controlHTTP := &http.Server{
		Handler:           NewControlServer(cfg.ControlToken, manager),
		ReadHeaderTimeout: 15 * time.Second,
	}
	proxyHTTP := &http.Server{
		Handler:           NewTailnetProxy(cfg.ProxySecret, manager.DialContext),
		ReadHeaderTimeout: 15 * time.Second,
	}

	errCh := make(chan error, 2)
	go func() {
		if err := controlHTTP.Serve(controlLn); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("control server: %w", err)
		}
	}()
	go func() {
		if err := proxyHTTP.Serve(proxyLn); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("proxy server: %w", err)
		}
	}()

	ready := ReadyMessage{
		Ready:       true,
		ControlAddr: controlLn.Addr().String(),
		ProxyAddr:   proxyLn.Addr().String(),
		MeshPort:    cfg.MeshPort,
	}
	readyBytes, err := json.Marshal(ready)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintln(os.Stdout, string(readyBytes)); err != nil {
		return fmt.Errorf("write ready message: %w", err)
	}

	if cfg.AutoUp {
		go func() {
			_, _ = manager.Up(context.Background(), UpRequest{
				Hostname:         cfg.Hostname,
				ControlURL:       cfg.ControlURL,
				AuthKey:          cfg.AuthKey,
				AllowPeerInbound: &cfg.AllowPeerInbound,
			})
		}()
	}

	// Watch stdin EOF so if parent Huma Desktop dies, sidecar exits cleanly with zero zombies.
	stdinClosed := make(chan struct{})
	go func() {
		_, _ = io.Copy(io.Discard, stdinReader)
		close(stdinClosed)
	}()

	sigCh := make(chan os.Signal, 2)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)

	var runErr error
	select {
	case <-stdinClosed:
	case <-sigCh:
	case runErr = <-errCh:
	}

	manager.Down()
	shutCtx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	_ = controlHTTP.Shutdown(shutCtx)
	_ = proxyHTTP.Shutdown(shutCtx)
	cancel()

	return runErr
}
