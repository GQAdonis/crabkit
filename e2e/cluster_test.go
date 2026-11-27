package e2e

import (
	"context"
	"net/http"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
)

// Two crabkit nodes sharing Redis (see e2e/run-cluster.sh). A participant
// joining through the node that does not own the room is forwarded to the
// owner; the API works through either node.
func TestClusterTwoNodes(t *testing.T) {
	urls := strings.Split(os.Getenv("CLUSTER_URLS"), ",")
	if len(urls) != 2 {
		t.Skip("CLUSTER_URLS=ws://a,ws://b not set")
	}
	room := "cluster-" + time.Now().Format("150405.000")
	info := func(id string) lksdk.ConnectInfo {
		return lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: id}
	}

	// publisher on node A
	pub, err := lksdk.ConnectToRoom(urls[0], info("pub-a"), &lksdk.RoomCallback{})
	require.NoError(t, err)
	defer pub.Disconnect()
	track, err := lksdk.NewLocalTrack(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeOpus, ClockRate: 48000, Channels: 2})
	require.NoError(t, err)
	stop := make(chan struct{})
	defer close(stop)
	track.OnBind(func() {
		go func() {
			for {
				select {
				case <-stop:
					return
				case <-time.After(20 * time.Millisecond):
					_ = track.WriteSample(media.Sample{Data: []byte{0xf8, 0xff, 0xfe}, Duration: 20 * time.Millisecond}, nil)
				}
			}
		}()
	})
	_, err = pub.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "mic"})
	require.NoError(t, err)

	// subscriber through node B
	var gotTrack, gotData sync.Once
	trackCh, dataCh := make(chan struct{}), make(chan struct{})
	sub, err := lksdk.ConnectToRoom(urls[1], info("sub-b"), &lksdk.RoomCallback{
		ParticipantCallback: lksdk.ParticipantCallback{
			OnTrackSubscribed: func(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, rp *lksdk.RemoteParticipant) {
				go func() {
					if _, _, err := tr.ReadRTP(); err == nil {
						gotTrack.Do(func() { close(trackCh) })
					}
				}()
			},
			OnDataPacket: func(d lksdk.DataPacket, _ lksdk.DataReceiveParams) {
				if u, ok := d.(*lksdk.UserDataPacket); ok && string(u.Payload) == "across-nodes" {
					gotData.Do(func() { close(dataCh) })
				}
			},
		},
	})
	require.NoError(t, err)
	defer sub.Disconnect()
	select {
	case <-trackCh:
	case <-time.After(10 * time.Second):
		t.Fatal("subscriber on node B got no media from publisher on node A")
	}
	require.NoError(t, pub.LocalParticipant.PublishDataPacket(lksdk.UserData([]byte("across-nodes")), lksdk.WithDataPublishReliable(true)))
	select {
	case <-dataCh:
	case <-time.After(5 * time.Second):
		t.Fatal("data did not cross nodes")
	}

	// server-initiated RPC through node B reaches the participant on node A
	require.NoError(t, pub.RegisterRpcMethod("where", func(d lksdk.RpcInvocationData) (string, error) { return "node-a", nil }))
	rpc := livekit.NewRoomServiceProtobufClient(strings.Replace(urls[1], "ws://", "http://", 1), http.DefaultClient)
	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: room}).ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	ctx, err := twirp.WithHTTPRequestHeaders(context.Background(), hdr)
	require.NoError(t, err)
	res, err := rpc.PerformRpc(ctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "pub-a", Method: "where"})
	require.NoError(t, err)
	require.Equal(t, "node-a", res.Payload)

	// the API works through either node
	for _, u := range urls {
		rs := lksdk.NewRoomServiceClient(strings.Replace(u, "ws://", "http://", 1), apiKey, apiSecret)
		parts, err := rs.ListParticipants(context.Background(), &livekit.ListParticipantsRequest{Room: room})
		require.NoError(t, err, u)
		require.Len(t, parts.Participants, 2, u)
		rooms, err := rs.ListRooms(context.Background(), &livekit.ListRoomsRequest{Names: []string{room}})
		require.NoError(t, err, u)
		require.Len(t, rooms.Rooms, 1, u)
	}
}
