package project

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestProjectRequests(t *testing.T) {
	p := proxy{shared: []string{"/Users/project/shared"}}
	for _, tc := range []struct {
		path       string
		auto, deny bool
	}{
		{"/Users/project/shared/sub", false, false},
		{"/Users/project/shared-other", true, false},
		{"/Users/project", false, true},
		{"/Users/project/../config", false, true},
		{"/var/run/docker.sock", false, false},
		{"/run/conjet-projects/other", false, true},
		{"/var/run/conjet-projects", false, true},
		{"data", false, false},
	} {
		auto, err := p.automatic(tc.path)
		if auto != tc.auto || (err != nil) != tc.deny {
			t.Errorf("%s: %t %v", tc.path, auto, err)
		}
	}
}

func TestInspectRestoresOnlyTheContainerMountSource(t *testing.T) {
	p := proxy{containers: map[string][]*mount{
		"mine": {{ID: "lease", Grant: json.RawMessage(`{"source":"/Users/user/repo/init.sql","file":true}`)}},
	}}
	const location = "/run/conjet-projects/lease/source"
	const entry = `{"Type":"bind","Source":"` + location + `"}`
	const mine = `{"Id":"mine","Mounts":[` + entry + `],"HostConfig":{"Mounts":[` + entry + `]},"Label":"` + location + `","Size":9007199254740993}`
	for _, body := range []string{mine, "[" + mine + `,{"Id":"other","Mounts":[` + entry + `]}]`} {
		resp := &http.Response{StatusCode: 200, Header: http.Header{}, Body: io.NopCloser(strings.NewReader(body))}
		if err := p.inspect(resp); err != nil {
			t.Fatal(err)
		}
		b, err := io.ReadAll(resp.Body)
		if err != nil || int64(len(b)) != resp.ContentLength || !json.Valid(b) ||
			strings.Count(string(b), "/Users/user/repo/init.sql") != 2 ||
			strings.Count(string(b), location) != strings.Count(body, location)-2 ||
			!strings.Contains(string(b), "9007199254740993") {
			t.Fatalf("unexpected inspect response %s (%v)", b, err)
		}
	}
}

func TestComposeMixedMounts(t *testing.T) {
	data := `{"HostConfig":{"Memory":9007199254740993,"Binds":["pg:/var/lib/postgresql:rw","/Users/user/repo/work:/work:rw"],"Mounts":[{"Type":"bind","ReadOnly":true,"Source":"/Users/user/repo/infra/migrations","Target":"/docker-entrypoint-initdb.d","BindOptions":{"CreateMountpoint":true}},{"Type":"volume","Source":"cache","Target":"/data"}]}}`
	r := httptest.NewRequest("POST", "/v1.47/containers/create", strings.NewReader(data))
	sources := map[string]bool{}
	p := proxy{}
	err := p.rewrite(r, func(path string, ro bool) (string, error) {
		sources[path] = ro
		return "/guest" + path, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(sources) != 2 || !sources["/Users/user/repo/infra/migrations"] || sources["/Users/user/repo/work"] {
		t.Fatal(sources)
	}
	var result struct {
		HostConfig struct {
			Memory int64
			Binds  []string
			Mounts []struct {
				Type, Source, Target string
				ReadOnly             bool
				BindOptions          struct{ CreateMountpoint bool }
			}
		}
	}
	if err = json.NewDecoder(r.Body).Decode(&result); err != nil {
		t.Fatal(err)
	}
	h := result.HostConfig
	if h.Memory != 9007199254740993 || len(h.Binds) != 1 || h.Binds[0] != "pg:/var/lib/postgresql:rw" || len(h.Mounts) != 3 {
		t.Fatalf("lost config: %+v", h)
	}
	if h.Mounts[0].BindOptions.CreateMountpoint || !h.Mounts[0].ReadOnly || h.Mounts[0].Target != "/docker-entrypoint-initdb.d" || h.Mounts[1].Source != "cache" || h.Mounts[2].Source != "/guest/Users/user/repo/work" {
		t.Fatal(h.Mounts)
	}
}

func TestRejectedSourceFailsTheWholeRequest(t *testing.T) {
	r := httptest.NewRequest("POST", "/containers/create", strings.NewReader(`{"Labels":{"com.docker.compose.project.working_dir":"/Users/test"},"HostConfig":{"Binds":["/Users/test/private:/mnt:ro"]}}`))
	p := proxy{}
	rejected := errors.New("not in client project")
	if err := p.rewrite(r, func(string, bool) (string, error) { return "", rejected }); !errors.Is(err, rejected) {
		t.Fatal(err)
	}
}
