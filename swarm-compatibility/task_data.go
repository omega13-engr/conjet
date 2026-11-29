package swarm

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"path"
	"strconv"
	"strings"

	"github.com/moby/swarmkit/v2/api"
)

const maxDataFiles = 8
const maxDataBytes = 20 << 10

func (c *controller) stageData(ctx context.Context, id string, spec *api.ContainerSpec) error {
	if len(spec.Secrets)+len(spec.Configs) > maxDataFiles {
		return errors.New("too many files for the isolated task")
	}
	type taskFile struct {
		Target           string `json:"target"`
		Mode             uint32 `json:"mode"`
		UID              uint32 `json:"uid"`
		GID              uint32 `json:"gid"`
		Data             []byte `json:"data"`
		ReadOnlyTaskData bool   `json:"read_only_task_data"`
	}
	files := make([]taskFile, 0, len(spec.Secrets)+len(spec.Configs))
	remaining := maxDataBytes
	written := map[string]bool{}
	add := func(name, uid, gid string, mode int64, data []byte) error {
		owner, err := strconv.ParseUint(uid, 10, 16)
		if err != nil {
			return errors.New("invalid numeric data file owner")
		}
		group, err := strconv.ParseUint(gid, 10, 16)
		if err != nil {
			return errors.New("invalid numeric data file group")
		}
		if !strings.HasPrefix(name, "/") || len(name) < 2 || len(name) > 90 || path.Clean(name) != name ||
			strings.HasPrefix(name, "/dev/") || strings.HasPrefix(name, "/proc/") ||
			strings.HasPrefix(name, "/sys/") || strings.HasPrefix(name, "/run/conjet/") ||
			mode < 0 || mode > 0777 || len(data) > remaining || written[name] {
			return errors.New("invalid isolated task file")
		}
		written[name] = true
		remaining -= len(data)
		files = append(files, taskFile{
			Target: name, Mode: uint32(mode), UID: uint32(owner), GID: uint32(group),
			Data: data, ReadOnlyTaskData: true,
		})
		return nil
	}
	for _, ref := range spec.Secrets {
		file := ref.GetFile()
		if file == nil || file.Name == "" || path.Base(file.Name) != file.Name {
			return errors.New("expected a named file under /run/secrets")
		}
		secret, err := c.data.Secrets().Get(ref.SecretID)
		if err != nil || secret == nil {
			return errors.New("task secret assignment unavailable")
		}
		if err := add("/run/secrets/"+file.Name, file.UID, file.GID, int64(file.Mode), secret.Spec.Data); err != nil {
			return err
		}
	}
	for _, ref := range spec.Configs {
		file := ref.GetFile()
		if file == nil {
			return errors.New("expected an isolated config file target")
		}
		config, err := c.data.Configs().Get(ref.ConfigID)
		if err != nil || config == nil {
			return errors.New("task config assignment unavailable")
		}
		if err := add(file.Name, file.UID, file.GID, int64(file.Mode), config.Spec.Data); err != nil {
			return err
		}
	}
	payload, err := json.Marshal(files)
	if err != nil {
		return err
	}
	defer clear(payload)
	return c.engine.send(ctx, http.MethodPut, "/conjet/swarm/tasks/"+id+"/files",
		"application/json", bytes.NewReader(payload), nil, http.StatusNoContent)
}
