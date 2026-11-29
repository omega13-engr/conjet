package gateway

import (
	"context"
	"errors"
	"io"
	"os"
	"reflect"
	"testing"

	control "github.com/moby/buildkit/api/services/control"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func TestPlanDefaultExport(t *testing.T) {
	request := &control.SolveRequest{
		Session:                 "fixture",
		Ref:                     "owned-build",
		ExporterDeprecated:      "moby",
		ExporterAttrsDeprecated: map[string]string{"name": "test:latest,conjet/repro:checked"},
	}
	out, capture, err := planDefaultExport(request)
	if err != nil || !capture {
		t.Fatalf("translation failed: %v", err)
	}
	want := map[string]string{
		"name": "docker.io/library/test:latest,docker.io/conjet/repro:checked",
		"tar":  "true",
	}
	if out.GetSession() != request.Session || out.GetRef() != request.Ref ||
		len(out.GetExporters()) != 1 || out.GetExporters()[0].GetType() != "docker" ||
		!reflect.DeepEqual(out.GetExporters()[0].GetAttrs(), want) ||
		out.GetExporterDeprecated() != "" || request.GetExporterDeprecated() != "moby" {
		t.Fatalf("unexpected translation: %v", out)
	}
	request.ExporterAttrsDeprecated["push"] = "true"
	if _, _, err := planDefaultExport(request); status.Code(err) != codes.Unimplemented {
		t.Fatalf("push must never be silently converted to a local load: %v", err)
	}
	request.Exporters = []*control.Exporter{{Type: "local"}}
	out, capture, err = planDefaultExport(request)
	if out != request || capture || err != nil {
		t.Fatalf("explicit exporter unexpectedly rewritten: %v", err)
	}
}

func TestArchiveBudgetAndCommit(t *testing.T) {
	ctx := context.Background()
	importer := func(_ context.Context, input io.Reader, tags string) error {
		data, err := io.ReadAll(input)
		if string(data) != "controlled" || tags != "z:verified" {
			t.Fatalf("unexpected archive or expected tags: %q %q", data, tags)
		}
		return err
	}
	complete := &archive{root: t.TempDir(), remaining: 10}
	writer, err := complete.open(map[string]string{"filename": "/private/ignored"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := writer.Write([]byte("controlled")); err != nil {
		t.Fatal(err)
	}
	if err := complete.importVerified(ctx, "z:verified", importer); err == nil {
		t.Fatal("unsealed archive was imported")
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	if err := complete.importVerified(ctx, "z:verified", importer); err != nil {
		t.Fatal(err)
	}
	if err := complete.remove(); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(complete.path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("owned archive remains: %v", err)
	}

	overflow := &archive{root: t.TempDir(), remaining: 2}
	writer, err = overflow.open(nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := writer.Write([]byte("too large")); !errors.Is(err, errArchiveLimit) {
		t.Fatalf("archive budget was not enforced: %v", err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	if err := overflow.importVerified(ctx, "z:verified", importer); err == nil {
		t.Fatal("partial archive was imported")
	}
	if err := overflow.remove(); err != nil {
		t.Fatal(err)
	}
}
