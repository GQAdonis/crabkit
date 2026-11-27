package e2e

import (
	"os"
	"strconv"
	"syscall"
	"testing"
	"time"

	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/stretchr/testify/require"
)

// Graceful shutdown (see e2e/run-shutdown.sh): the first SIGTERM drains and
// keeps connected participants, the second closes rooms with SERVER_SHUTDOWN.
func TestGracefulShutdown(t *testing.T) {
	pid, _ := strconv.Atoi(os.Getenv("SERVER_PID"))
	if pid == 0 {
		t.Skip("SERVER_PID not set")
	}
	proc, err := os.FindProcess(pid)
	require.NoError(t, err)

	reason := make(chan struct{}, 1)
	room := "shutdown-" + time.Now().Format("150405.000")
	r := connect(t, room, "stayer", &lksdk.RoomCallback{
		OnDisconnected: func() {
			select {
			case reason <- struct{}{}:
			default:
			}
		},
	})

	require.NoError(t, proc.Signal(syscall.SIGTERM))
	select {
	case <-reason:
		t.Fatal("participant disconnected by the first SIGTERM (should drain)")
	case <-time.After(2 * time.Second):
	}
	require.NoError(t, proc.Signal(syscall.Signal(0)), "server exited while draining")

	require.NoError(t, proc.Signal(syscall.SIGTERM))
	select {
	case <-reason:
		require.Equal(t, livekit.DisconnectReason_SERVER_SHUTDOWN, r.DisconnectReason())
	case <-time.After(5 * time.Second):
		t.Fatal("participant not disconnected by the second SIGTERM")
	}
	deadline := time.Now().Add(5 * time.Second)
	for proc.Signal(syscall.Signal(0)) == nil {
		require.True(t, time.Now().Before(deadline), "server did not exit")
		time.Sleep(50 * time.Millisecond)
	}
}
