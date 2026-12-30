package project

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"path/filepath"
	"strconv"
	"strings"
)

const maxCreate = 4 << 20

func within(path, root string) bool { return path == root || strings.HasPrefix(path, root+"/") }

// Preserve explicit Lima mounts and guest-only sources. An enclosing
// automatic share must never flatten a more specific permission.
func (p *proxy) automatic(path string) (bool, error) {
	if !filepath.IsAbs(path) {
		return false, nil
	}
	clean := filepath.Clean(path)
	if within(clean, strings.TrimSuffix(guestRoot, "/")) || within(clean, "/var/run/conjet-projects") {
		return false, errors.New("reserved project mount path")
	}
	for _, root := range []string{"/Users", "/Volumes", "/private", "/tmp", "/var/folders"} {
		if !within(path, root) {
			continue
		}
		if clean != path {
			return false, errors.New("non-canonical host bind source")
		}
		for _, share := range p.shared {
			if within(path, share) {
				return false, nil
			}
			if within(share, path) {
				return false, errors.New("project bind overlaps a configured share")
			}
		}
		return true, nil
	}
	return false, nil
}

// Keep Docker inspect and Compose's view of bind sources in host coordinates.
// Only replace exact mount fields recorded for this full container ID. Never
// substitute guest paths in arbitrary strings, labels, or environment values.
func (p *proxy) describe(container map[string]any) bool {
	id, _ := container["Id"].(string)
	p.mu.Lock()
	defer p.mu.Unlock()
	leases := p.containers[id]
	if len(leases) == 0 {
		return false
	}
	changed := false
	host, _ := container["HostConfig"].(map[string]any)
	for _, config := range []map[string]any{container, host} {
		mounts, _ := config["Mounts"].([]any)
		for _, item := range mounts {
			m, _ := item.(map[string]any)
			source, _ := m["Source"].(string)
			if m["Type"] != "bind" || !strings.HasPrefix(source, guestRoot) {
				continue
			}
			for _, lease := range leases {
				var g sourceInfo
				if json.Unmarshal(lease.Grant, &g) == nil && source == g.path(lease.ID) {
					m["Source"] = g.Source
					changed = true
					break
				}
			}
		}
	}
	return changed
}

func (p *proxy) inspect(resp *http.Response) error {
	if resp.StatusCode != http.StatusOK || resp.ContentLength > maxCreate || resp.Header.Get("Content-Encoding") != "" {
		return nil
	}
	b, err := io.ReadAll(io.LimitReader(resp.Body, maxCreate+1))
	if err != nil {
		return err
	}
	if len(b) > maxCreate {
		resp.Body = struct {
			io.Reader
			io.Closer
		}{io.MultiReader(bytes.NewReader(b), resp.Body), resp.Body}
		return nil
	}
	resp.Body.Close()
	resp.Body = io.NopCloser(bytes.NewReader(b))
	if !bytes.Contains(b, []byte(guestRoot)) {
		return nil
	}
	var value any
	dec := json.NewDecoder(bytes.NewReader(b))
	dec.UseNumber()
	if err = dec.Decode(&value); err != nil {
		return nil
	}
	changed := false
	switch v := value.(type) {
	case []any:
		for _, entry := range v {
			container, _ := entry.(map[string]any)
			if p.describe(container) {
				changed = true
			}
		}
	case map[string]any:
		changed = p.describe(v)
	}
	if !changed {
		return nil
	}
	b, err = json.Marshal(value)
	if err != nil {
		return err
	}
	resp.Body = io.NopCloser(bytes.NewReader(b))
	resp.ContentLength = int64(len(b))
	resp.Header.Set("Content-Length", strconv.Itoa(len(b)))
	resp.TransferEncoding = nil
	return nil
}

func body(r *http.Request, b []byte) {
	r.Body = io.NopCloser(bytes.NewReader(b))
	r.ContentLength = int64(len(b))
	r.TransferEncoding = nil
	r.Header.Del("Content-Length")
}

// Only container creation is buffered. Keep JSON numbers lossless and never
// interpret named volumes as paths. Docker must fail if a relay disappears,
// never create an empty replacement directory on the guest disk.
func (p *proxy) rewrite(r *http.Request, open func(string, bool) (string, error)) error {
	original, err := io.ReadAll(io.LimitReader(r.Body, maxCreate+1))
	r.Body.Close()
	if err != nil || len(original) > maxCreate {
		return errors.New("invalid or oversized container definition")
	}
	body(r, original)
	var payload map[string]any
	dec := json.NewDecoder(bytes.NewReader(original))
	dec.UseNumber()
	if err = dec.Decode(&payload); err != nil || dec.Decode(&struct{}{}) != io.EOF {
		return errors.New("invalid Docker create request")
	}
	host, _ := payload["HostConfig"].(map[string]any)
	mounts, _ := host["Mounts"].([]any)
	binds, _ := host["Binds"].([]any)
	kept := make([]any, 0, len(binds))
	changed := false
	for _, v := range mounts {
		m, _ := v.(map[string]any)
		if m["Type"] != "bind" {
			continue
		}
		src, _ := m["Source"].(string)
		auto, err := p.automatic(src)
		if err != nil {
			return err
		}
		if !auto {
			continue
		}
		ro, valid := m["ReadOnly"].(bool)
		if !valid && m["ReadOnly"] != nil {
			return errors.New("invalid bind mode")
		}
		if m["Source"], err = open(src, ro); err != nil {
			return err
		}
		if opts, ok := m["BindOptions"].(map[string]any); ok {
			opts["CreateMountpoint"] = false
		}
		changed = true
	}
	for _, v := range binds {
		s, _ := v.(string)
		fields := strings.Split(s, ":")
		auto, err := p.automatic(fields[0])
		if err != nil {
			return err
		}
		if !auto {
			kept = append(kept, v)
			continue
		}
		if len(fields) < 2 || len(fields) > 3 || !strings.HasPrefix(fields[1], "/") || len(fields) == 3 && fields[2] != "ro" && fields[2] != "rw" {
			return errors.New("unsupported project bind mode")
		}
		ro := len(fields) == 3 && fields[2] == "ro"
		path, err := open(fields[0], ro)
		if err != nil {
			return err
		}
		mounts = append(mounts, map[string]any{"Type": "bind", "Source": path, "Target": fields[1], "ReadOnly": ro})
		changed = true
	}
	if !changed {
		return nil
	}
	host["Mounts"] = mounts
	host["Binds"] = kept
	data, err := json.Marshal(payload)
	if err == nil {
		body(r, data)
	}
	return err
}
