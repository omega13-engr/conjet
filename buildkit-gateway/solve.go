package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"

	"github.com/distribution/reference"
	control "github.com/moby/buildkit/api/services/control"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"
)

func planDefaultExport(request *control.SolveRequest) (*control.SolveRequest, bool, error) {
	if request == nil {
		return nil, false, status.Error(codes.InvalidArgument, "missing BuildKit Solve request")
	}
	exporters := request.GetExporters()
	if len(exporters) == 0 && request.GetExporterDeprecated() != "" {
		exporters = []*control.Exporter{{
			Type: request.GetExporterDeprecated(), Attrs: request.GetExporterAttrsDeprecated(),
		}}
	}
	moby := false
	for _, exporter := range exporters {
		moby = moby || exporter.GetType() == "moby"
	}
	if !moby {
		return request, false, nil
	}
	if len(exporters) != 1 {
		return nil, false, status.Error(codes.Unimplemented, "native default builds require a single image exporter")
	}
	if request.GetSession() == "" {
		return nil, false, status.Error(codes.InvalidArgument, "native default build requires a BuildKit session")
	}

	attrs := exporters[0].GetAttrs()
	translated := make(map[string]string, len(attrs)+1)
	for key, value := range attrs {
		switch key {
		case "name":
			var tags []string
			for _, name := range strings.Split(value, ",") {
				parsed, err := reference.ParseNormalizedNamed(name)
				if err != nil {
					return nil, false, status.Error(codes.InvalidArgument, "invalid default image tag")
				}
				if _, digested := parsed.(reference.Digested); digested {
					return nil, false, status.Error(codes.InvalidArgument, "default image export requires repository tags")
				}
				tags = append(tags, reference.TagNameOnly(parsed).String())
			}
			translated[key] = strings.Join(tags, ",")
		case "compression", "compression-level", "force-compression", "source-date-epoch":
			translated[key] = value
		case "push", "push-by-digest", "prefer-image-digest", "registry.insecure", "unpack", "oci-artifact", "oci-mediatypes":
			if value != "false" {
				return nil, false, status.Errorf(codes.Unimplemented, "unsupported native default image exporter option %q", key)
			}
		default:
			return nil, false, status.Errorf(codes.Unimplemented, "unsupported native default image exporter option %q", key)
		}
	}
	if translated["name"] == "" {
		return nil, false, status.Error(codes.Unimplemented, "native default builds require an image tag")
	}
	translated["tar"] = "true"
	// The Docker exporter sends a real Docker archive over the reverse session.
	forward := proto.CloneOf(request)
	forward.ExporterDeprecated = ""
	forward.ExporterAttrsDeprecated = nil
	forward.Exporters = []*control.Exporter{{Type: "docker", Attrs: translated}}
	return forward, true, nil
}

var errArchiveLimit = errors.New("default build image archive exceeds the configured limit")

type archive struct {
	mu        sync.Mutex
	root      string
	path      string
	remaining int64
	file      *os.File
	sealed    bool
	failed    bool
}

// The worker chooses neither the output path nor the byte budget.
func (a *archive) open(_ map[string]string) (io.WriteCloser, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.path != "" {
		return nil, errors.New("default build archive already opened")
	}
	file, err := os.CreateTemp(a.root, "default-build-*.tar")
	if err != nil {
		return nil, err
	}
	a.file, a.path = file, file.Name()
	return a, nil
}

func (a *archive) Write(data []byte) (int, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.file == nil || a.failed {
		return 0, os.ErrClosed
	}
	if int64(len(data)) > a.remaining {
		a.failed = true
		return 0, errArchiveLimit
	}
	n, err := a.file.Write(data)
	a.remaining -= int64(n)
	if err != nil {
		a.failed = true
	}
	return n, err
}

func (a *archive) Close() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.file == nil {
		return os.ErrClosed
	}
	err := a.file.Close()
	a.file = nil
	a.sealed = !a.failed && err == nil
	return err
}

func (a *archive) importVerified(
	ctx context.Context, expectedTags string,
	importArchive func(context.Context, io.Reader, string) error,
) error {
	a.mu.Lock()
	if !a.sealed || filepath.Dir(a.path) != a.root {
		a.mu.Unlock()
		return errors.New("default build did not deliver a complete image archive")
	}
	path := a.path
	a.mu.Unlock()
	file, err := os.Open(path)
	if err != nil {
		return fmt.Errorf("open default build archive: %w", err)
	}
	defer file.Close()
	return importArchive(ctx, file, expectedTags)
}

func (a *archive) remove() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.file != nil {
		a.file.Close()
		a.file = nil
	}
	if a.path == "" {
		return nil
	}
	return os.Remove(a.path)
}
