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

type mixedNode struct {
	name, url, id string
}

func (n mixedNode) http() string { return strings.Replace(n.url, "ws://", "http://", 1) }

// MIXED_A / MIXED_B = "name,ws://host:port,nodeID" (see e2e/run-mixed.sh and
// e2e/run-cluster.sh); a node named "livekit" is a livekit-server node.
func mixedNodes(t *testing.T) (a, b mixedNode) {
	parse := func(env string) mixedNode {
		v := strings.Split(os.Getenv(env), ",")
		if len(v) != 3 {
			t.Skipf("%s=name,ws://host,nodeID not set (see e2e/run-mixed.sh)", env)
		}
		return mixedNode{v[0], v[1], v[2]}
	}
	return parse("MIXED_A"), parse("MIXED_B")
}

// Two nodes in one cluster: a crabkit node and a livekit-server node
// (e2e/run-mixed.sh), or two crabkit nodes forwarding over psrpc
// (e2e/run-cluster.sh psrpc|fallback). For a room on either node, a
// participant whose WebSocket lands on the other node is relayed over psrpc
// (Signal.RelaySignal), and the RoomService of either node reaches the room
// (RoomManager, Room and Participant services).
func TestMixedCluster(t *testing.T) {
	a, b := mixedNodes(t)
	for _, c := range []struct{ owner, other mixedNode }{{a, b}, {b, a}} {
		t.Run("room-on-"+c.owner.name, func(t *testing.T) { mixedRoom(t, c.owner, c.other) })
		// WHIP through the other node (WHIP.Create, WHIPParticipant)
		t.Run("whip-room-on-"+c.owner.name, func(t *testing.T) {
			room := "mixed-whip-" + c.owner.name + "-" + time.Now().Format("150405.000")
			api := lksdk.NewRoomServiceClient(c.other.http(), apiKey, apiSecret)
			_, err := api.CreateRoom(context.Background(), &livekit.CreateRoomRequest{Name: room, NodeId: c.owner.id})
			require.NoError(t, err)
			runWHIP(t, c.owner.url, c.other.http(), room, c.owner.name == "livekit")
		})
		if c.owner.name != "livekit" {
			// MoveParticipant to a room on the other node (by reconnect)
			t.Run("move-from-"+c.owner.name+"-to-"+c.other.name, func(t *testing.T) { moveAcross(t, c.owner, c.other) })
		}
		if c.owner.name != "livekit" && c.other.name != "livekit" {
			// ForwardParticipant to a room on the other node (forward link)
			t.Run("forward-from-"+c.owner.name+"-to-"+c.other.name, func(t *testing.T) {
				src := "mixed-fwd-" + c.owner.name + "-" + time.Now().Format("150405.000")
				dest := src + "-dest"
				ctx := context.Background()
				_, err := lksdk.NewRoomServiceClient(c.owner.http(), apiKey, apiSecret).CreateRoom(ctx, &livekit.CreateRoomRequest{Name: src, NodeId: c.owner.id})
				require.NoError(t, err)
				_, err = lksdk.NewRoomServiceClient(c.other.http(), apiKey, apiSecret).CreateRoom(ctx, &livekit.CreateRoomRequest{Name: dest, NodeId: c.other.id})
				require.NoError(t, err)
				if os.Getenv("MIXED_UNREACHABLE") == c.other.name {
					// media needs a direct connection: a clear error instead
					joinRoomAt(t, c.owner.url, src, "speaker", lksdk.NewRoomCallback())
					api, actx := destRoomClientAt(t, c.owner.http(), src, dest)
					_, err := api.ForwardParticipant(actx, &livekit.ForwardParticipantRequest{Room: src, Identity: "speaker", DestinationRoom: dest})
					require.Error(t, err)
					require.Equal(t, twirp.Unavailable, err.(twirp.Error).Code())
					require.Contains(t, err.Error(), "destination node unreachable")
					return
				}
				runForward(t, endpoint{c.owner.url, c.owner.http()}, endpoint{c.other.url, c.other.http()}, src, dest)
			})
		}
	}
}

func moveAcross(t *testing.T, owner, other mixedNode) {
	ctx := context.Background()
	src := "mixed-move-" + owner.name + "-" + time.Now().Format("150405.000")
	dest := src + "-dest"
	_, err := lksdk.NewRoomServiceClient(owner.http(), apiKey, apiSecret).CreateRoom(ctx, &livekit.CreateRoomRequest{Name: src, NodeId: owner.id})
	require.NoError(t, err)
	_, err = lksdk.NewRoomServiceClient(other.http(), apiKey, apiSecret).CreateRoom(ctx, &livekit.CreateRoomRequest{Name: dest, NodeId: other.id})
	require.NoError(t, err)

	moverRTP := &rtpCounter{}
	cb := lksdk.NewRoomCallback()
	cb.ParticipantCallback.OnTrackSubscribed = moverRTP.onTrack
	moved := make(chan string, 1)
	cb.OnRoomMoved = func(name, _ string) { moved <- name }
	mover, err := lksdk.ConnectToRoom(owner.url, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: src, ParticipantIdentity: "mover"}, cb)
	require.NoError(t, err)
	defer mover.Disconnect()
	require.Equal(t, owner.id, mover.ServerInfo().GetNodeId())
	publishMic(t, mover, "mover-mic")

	residentRTP := &rtpCounter{}
	rcb := lksdk.NewRoomCallback()
	rcb.ParticipantCallback.OnTrackSubscribed = residentRTP.onTrack
	resident, err := lksdk.ConnectToRoom(other.url, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: dest, ParticipantIdentity: "resident"}, rcb)
	require.NoError(t, err)
	defer resident.Disconnect()
	publishMic(t, resident, "resident-mic")

	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: src, DestinationRoom: dest}).ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	rctx, err := twirp.WithHTTPRequestHeaders(ctx, hdr)
	require.NoError(t, err)
	_, err = livekit.NewRoomServiceProtobufClient(owner.http(), http.DefaultClient).
		MoveParticipant(rctx, &livekit.MoveParticipantRequest{Room: src, Identity: "mover", DestinationRoom: dest})
	require.NoError(t, err)
	select {
	case name := <-moved:
		require.Equal(t, dest, name)
	case <-time.After(5 * time.Second):
		t.Fatal("no RoomMoved")
	}
	waitUntil(t, 20*time.Second, "media both ways in the destination", func() bool {
		return residentRTP.get("mover").Load() > 25 && moverRTP.get("resident").Load() > 25
	})
	require.Equal(t, other.id, mover.ServerInfo().GetNodeId(), "the mover reconnected to the destination's node")
	res, err := lksdk.NewRoomServiceClient(other.http(), apiKey, apiSecret).ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: dest})
	require.NoError(t, err)
	require.ElementsMatch(t, []string{"mover", "resident"}, identities(res.Participants))
}

func hasDispatch(l *livekit.ListAgentDispatchResponse, id string) bool {
	for _, d := range l.AgentDispatches {
		if d.Id == id {
			return true
		}
	}
	return false
}

func waitFor(t *testing.T, ch <-chan struct{}, d time.Duration, what string) {
	t.Helper()
	select {
	case <-ch:
	case <-time.After(d):
		t.Fatal(what)
	}
}

func mixedRoom(t *testing.T, owner, other mixedNode) {
	room := "mixed-" + owner.name + "-" + time.Now().Format("150405.000")
	ctx := context.Background()
	ownerAPI := lksdk.NewRoomServiceClient(owner.http(), apiKey, apiSecret)
	otherAPI := lksdk.NewRoomServiceClient(other.http(), apiKey, apiSecret)

	// created through the other node's API, placed on the owner
	created, err := otherAPI.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: room, NodeId: owner.id, Metadata: "m0"})
	require.NoError(t, err)
	require.Equal(t, room, created.Name)
	require.NotEmpty(t, created.Sid)

	info := func(id string) lksdk.ConnectInfo {
		return lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: room, ParticipantIdentity: id}
	}

	// publisher through the other node: its signalling is relayed
	pubGone := make(chan struct{})
	var pubGoneOnce sync.Once
	pub, err := lksdk.ConnectToRoom(other.url, info("pub"), &lksdk.RoomCallback{
		OnDisconnected: func() { pubGoneOnce.Do(func() { close(pubGone) }) },
	})
	require.NoError(t, err)
	defer pub.Disconnect()
	require.Equal(t, owner.id, pub.ServerInfo().GetNodeId(), "the room runs on its owner")
	require.Equal(t, created.Sid, pub.SID())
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
	trackPub, err := pub.LocalParticipant.PublishTrack(track, &lksdk.TrackPublicationOptions{Name: "mic"})
	require.NoError(t, err)
	require.NoError(t, pub.RegisterRpcMethod("where", func(d lksdk.RpcInvocationData) (string, error) { return "pub:" + d.Payload, nil }))

	// subscriber directly on the owner
	var (
		mu                                     sync.Mutex
		onces                                  = map[string]*sync.Once{}
		gotTrack, gotData, gotAPIData, gotMeta = make(chan struct{}), make(chan struct{}), make(chan struct{}), make(chan struct{})
		gotRoomMeta, gotMuted, subGone         = make(chan struct{}), make(chan struct{}), make(chan struct{})
	)
	fire := func(name string, ch chan struct{}) {
		mu.Lock()
		o, ok := onces[name]
		if !ok {
			o = &sync.Once{}
			onces[name] = o
		}
		mu.Unlock()
		o.Do(func() { close(ch) })
	}
	sub, err := lksdk.ConnectToRoom(owner.url, info("sub"), &lksdk.RoomCallback{
		OnDisconnected: func() { fire("gone", subGone) },
		OnRoomMetadataChanged: func(m string) {
			if m == "m1" {
				fire("roommeta", gotRoomMeta)
			}
		},
		ParticipantCallback: lksdk.ParticipantCallback{
			OnTrackSubscribed: func(tr *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
				go func() {
					if _, _, err := tr.ReadRTP(); err == nil {
						fire("track", gotTrack)
					}
				}()
			},
			OnDataPacket: func(d lksdk.DataPacket, p lksdk.DataReceiveParams) {
				if u, ok := d.(*lksdk.UserDataPacket); ok {
					switch string(u.Payload) {
					case "from-pub":
						fire("data", gotData)
					case "from-api":
						fire("apidata", gotAPIData)
					}
				}
			},
			OnMetadataChanged: func(_ string, p lksdk.Participant) {
				if p.Identity() == "pub" && p.Metadata() == "pm" {
					fire("meta", gotMeta)
				}
			},
			OnTrackMuted: func(_ lksdk.TrackPublication, p lksdk.Participant) {
				if p.Identity() == "pub" {
					fire("muted", gotMuted)
				}
			},
		},
	})
	require.NoError(t, err)
	defer sub.Disconnect()
	require.Equal(t, owner.id, sub.ServerInfo().GetNodeId())

	waitFor(t, gotTrack, 15*time.Second, "subscriber got no media from the relayed publisher")
	require.NoError(t, pub.LocalParticipant.PublishDataPacket(lksdk.UserData([]byte("from-pub")), lksdk.WithDataPublishReliable(true)))
	waitFor(t, gotData, 5*time.Second, "data from the relayed publisher did not arrive")

	// the API of both nodes reaches the room
	for _, api := range []*lksdk.RoomServiceClient{otherAPI, ownerAPI} {
		require.Eventually(t, func() bool {
			res, err := api.ListParticipants(ctx, &livekit.ListParticipantsRequest{Room: room})
			return err == nil && len(res.Participants) == 2
		}, 5*time.Second, 100*time.Millisecond)
		p, err := api.GetParticipant(ctx, &livekit.RoomParticipantIdentity{Room: room, Identity: "pub"})
		require.NoError(t, err)
		require.Equal(t, "pub", p.Identity)
		rooms, err := api.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{room}})
		require.NoError(t, err)
		require.Len(t, rooms.Rooms, 1)
	}

	_, err = otherAPI.UpdateParticipant(ctx, &livekit.UpdateParticipantRequest{Room: room, Identity: "pub", Metadata: "pm"})
	require.NoError(t, err)
	waitFor(t, gotMeta, 5*time.Second, "participant metadata update did not reach the room")

	_, err = otherAPI.SendData(ctx, &livekit.SendDataRequest{Room: room, Data: []byte("from-api"), Kind: livekit.DataPacket_RELIABLE})
	require.NoError(t, err)
	waitFor(t, gotAPIData, 5*time.Second, "SendData did not reach the room")

	r, err := otherAPI.UpdateRoomMetadata(ctx, &livekit.UpdateRoomMetadataRequest{Room: room, Metadata: "m1"})
	require.NoError(t, err)
	require.Equal(t, "m1", r.Metadata)
	waitFor(t, gotRoomMeta, 5*time.Second, "room metadata update did not reach the room")

	rpcCli := livekit.NewRoomServiceProtobufClient(other.http(), http.DefaultClient)
	tok, err := auth.NewAccessToken(apiKey, apiSecret).SetVideoGrant(&auth.VideoGrant{RoomAdmin: true, Room: room}).ToJWT()
	require.NoError(t, err)
	hdr := http.Header{}
	hdr.Set("Authorization", "Bearer "+tok)
	rctx, err := twirp.WithHTTPRequestHeaders(ctx, hdr)
	require.NoError(t, err)
	res, err := rpcCli.PerformRpc(rctx, &livekit.PerformRpcRequest{Room: room, DestinationIdentity: "pub", Method: "where", Payload: "x"})
	require.NoError(t, err)
	require.Equal(t, "pub:x", res.Payload)

	_, err = otherAPI.MutePublishedTrack(ctx, &livekit.MuteRoomTrackRequest{Room: room, Identity: "pub", TrackSid: trackPub.SID(), Muted: true})
	require.NoError(t, err)
	waitFor(t, gotMuted, 5*time.Second, "mute did not reach the room")

	// agent dispatch through the other node (AgentDispatchInternal)
	ad := lksdk.NewAgentDispatchServiceClient(other.http(), apiKey, apiSecret)
	d, err := ad.CreateDispatch(ctx, &livekit.CreateAgentDispatchRequest{Room: room, AgentName: "nobody", Metadata: "md"})
	require.NoError(t, err)
	require.NotEmpty(t, d.Id)
	require.Equal(t, "md", d.Metadata)
	for _, n := range []mixedNode{other, owner} {
		list, err := lksdk.NewAgentDispatchServiceClient(n.http(), apiKey, apiSecret).
			ListDispatch(ctx, &livekit.ListAgentDispatchRequest{Room: room})
		require.NoError(t, err, n.name)
		require.True(t, hasDispatch(list, d.Id), n.name)
	}
	_, err = ad.DeleteDispatch(ctx, &livekit.DeleteAgentDispatchRequest{Room: room, DispatchId: d.Id})
	require.NoError(t, err)
	list, err := ad.ListDispatch(ctx, &livekit.ListAgentDispatchRequest{Room: room})
	require.NoError(t, err)
	require.False(t, hasDispatch(list, d.Id))

	_, err = otherAPI.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: room, Identity: "sub"})
	require.NoError(t, err)
	waitFor(t, subGone, 5*time.Second, "removed participant was not disconnected")
	_, err = otherAPI.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: room, Identity: "nobody"})
	require.Error(t, err)

	_, err = otherAPI.DeleteRoom(ctx, &livekit.DeleteRoomRequest{Room: room})
	require.NoError(t, err)
	waitFor(t, pubGone, 5*time.Second, "relayed participant was not disconnected by DeleteRoom")
	require.Eventually(t, func() bool {
		rooms, err := ownerAPI.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{room}})
		return err == nil && len(rooms.Rooms) == 0
	}, 5*time.Second, 100*time.Millisecond)
}
