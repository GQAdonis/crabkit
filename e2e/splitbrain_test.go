package e2e

import (
	"context"
	"net/http"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
)

// Node A is cut off from Redis (see e2e/run-splitbrain.sh) while it hosts a
// room; node B takes the room over for a new participant. When A reaches
// Redis again it gives the room up: its participant is told to reconnect
// and lands in B's copy, so the two participants meet in one room.
func TestSplitBrainHeals(t *testing.T) {
	urls := strings.Split(os.Getenv("SPLIT_URLS"), ",")
	if len(urls) != 2 {
		t.Skip("SPLIT_URLS=ws://a,ws://b not set")
	}
	sh := func(env string) {
		out, err := exec.Command("sh", "-c", os.Getenv(env)).CombinedOutput()
		require.NoError(t, err, "%s: %s", env, out)
	}
	deadAfter, err := time.ParseDuration(os.Getenv("SPLIT_DEAD_AFTER"))
	require.NoError(t, err)
	room := "split-" + time.Now().Format("150405.000")

	// the room on node A
	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomCreate: true}).ToJWT()
	require.NoError(t, err)
	svc := livekit.NewRoomServiceProtobufClient(strings.Replace(urls[0], "ws://", "http://", 1), http.DefaultClient)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	ctx, err := twirp.WithHTTPRequestHeaders(context.Background(), hdr)
	require.NoError(t, err)
	_, err = svc.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: room, NodeId: os.Getenv("SPLIT_NODE_A")})
	require.NoError(t, err)

	info := func(id string) lksdk.ConnectInfo {
		return lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: id}
	}
	reconnected := make(chan struct{}, 1)
	a, err := lksdk.ConnectToRoom(urls[0], info("on-a"), &lksdk.RoomCallback{
		OnReconnected: func() {
			select {
			case reconnected <- struct{}{}:
			default:
			}
		},
	})
	require.NoError(t, err)
	defer a.Disconnect()

	// cut A off; once its heartbeat is older than node_dead_after, B takes
	// the room over for a new participant
	sh("SPLIT_CUT")
	time.Sleep(deadAfter + 2*time.Second)
	b, err := lksdk.ConnectToRoom(urls[1], info("on-b"), &lksdk.RoomCallback{})
	require.NoError(t, err)
	defer b.Disconnect()
	require.Empty(t, b.GetRemoteParticipants(), "B's copy starts without A's participant")

	// heal: A evicts its copy, its participant reconnects into B's
	sh("SPLIT_HEAL")
	select {
	case <-reconnected:
	case <-time.After(30 * time.Second):
		t.Fatal("participant on A was not moved")
	}
	require.Eventually(t, func() bool {
		return a.GetParticipantByIdentity("on-b") != nil && b.GetParticipantByIdentity("on-a") != nil
	}, 15*time.Second, 100*time.Millisecond, "participants meet in one room")
}
