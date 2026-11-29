package gateway

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestSolveCanWaitForAConcurrentOwnedSession(t *testing.T) {
	var bridge controlBridge
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	id := strings.Repeat("r", 25)
	type result struct {
		session *reverseSession
		err     error
	}
	resultCh := make(chan result, 1)
	go func() {
		session, err := bridge.waitForSession(ctx, id)
		resultCh <- result{session, err}
	}()
	for {
		bridge.mu.Lock()
		waiting := bridge.changed != nil
		bridge.mu.Unlock()
		if waiting {
			break
		}
		select {
		case <-ctx.Done():
			t.Fatal("Solve did not start waiting for its session")
		case <-time.After(time.Millisecond):
		}
	}
	expected := &reverseSession{}
	slot := &sessionSlot{ready: make(chan struct{})}
	bridge.mu.Lock()
	bridge.sessions = map[string]*sessionSlot{id: slot}
	close(bridge.changed)
	bridge.changed = nil
	bridge.mu.Unlock()
	slot.session = expected
	close(slot.ready)
	if result := <-resultCh; result.err != nil || result.session != expected {
		t.Fatalf("Solve did not acquire its session: %v", result.err)
	}
}
