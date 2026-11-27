package io

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
)

// EGRESS_OUT is the host directory mounted as /out in the egress container.
func egressOut(t *testing.T) string {
	d := os.Getenv("EGRESS_OUT")
	require.NotEmpty(t, d, "EGRESS_OUT not set")
	return d
}

func probeDuration(t *testing.T, path string) float64 {
	out, err := exec.Command("ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path).Output()
	require.NoError(t, err, "ffprobe %s", path)
	d, err := strconv.ParseFloat(strings.TrimSpace(string(out)), 64)
	require.NoError(t, err)
	return d
}

func probeStreams(t *testing.T, path string) string {
	out, err := exec.Command("ffprobe", "-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0", path).Output()
	require.NoError(t, err)
	return strings.Join(strings.Fields(string(out)), ",")
}

func waitEgress(t *testing.T, ec *lksdk.EgressClient, id string, d time.Duration, want ...livekit.EgressStatus) *livekit.EgressInfo {
	var last *livekit.EgressInfo
	waitFor(t, d, fmt.Sprintf("egress %s in %v", id, want), func() bool {
		res, err := ec.ListEgress(context.Background(), &livekit.ListEgressRequest{EgressId: id})
		if err != nil || len(res.Items) != 1 {
			return false
		}
		last = res.Items[0]
		for _, w := range want {
			if last.Status == w {
				return true
			}
		}
		return false
	})
	return last
}

func TestEgress(t *testing.T) {
	requireService(t, "egress")
	out := egressOut(t)
	media := os.Getenv("MEDIA_DIR")
	hooks := startHooks(t)
	ctx := context.Background()
	ec := lksdk.NewEgressClient(host, apiKey, apiSecret)
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("egress-%d", time.Now().UnixNano())

	// permissions: roomRecord is required
	requireUnauthenticated(t, "/twirp/livekit.Egress/ListEgress", &auth.VideoGrant{RoomAdmin: true, Room: room})
	// a start for a room that does not exist
	_, err := ec.StartTrackEgress(ctx, &livekit.TrackEgressRequest{RoomName: room, TrackId: "TR_none",
		Output: &livekit.TrackEgressRequest_File{File: &livekit.DirectFileOutput{Filepath: "/out/x.ogg"}}})
	var te twirp.Error
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.NotFound, te.Code(), te.Msg())

	pub := connect(t, room, "alice")
	video, audio := publishMedia(t, pub, filepath.Join(media, "video.ivf"), filepath.Join(media, "audio.ogg"))
	time.Sleep(time.Second)

	// track egress: the audio track to an Ogg file
	trackInfo, err := ec.StartTrackEgress(ctx, &livekit.TrackEgressRequest{
		RoomName: room, TrackId: audio.SID(),
		Output: &livekit.TrackEgressRequest_File{File: &livekit.DirectFileOutput{Filepath: "/out/" + room + "-track-{track_id}.ogg"}},
	})
	require.NoError(t, err)
	require.NotEmpty(t, trackInfo.EgressId)
	require.Equal(t, room, trackInfo.RoomName)

	// room composite: grid layout to MP4 (Chrome renders the room)
	compInfo, err := ec.StartRoomCompositeEgress(ctx, &livekit.RoomCompositeEgressRequest{
		RoomName: room, Layout: "grid",
		FileOutputs: []*livekit.EncodedFileOutput{{FileType: livekit.EncodedFileType_MP4, Filepath: "/out/" + room + "-composite.mp4"}},
	})
	require.NoError(t, err)

	// participant egress: alice's camera + mic to MP4
	partInfo, err := ec.StartParticipantEgress(ctx, &livekit.ParticipantEgressRequest{
		RoomName: room, Identity: "alice",
		FileOutputs: []*livekit.EncodedFileOutput{{FileType: livekit.EncodedFileType_MP4, Filepath: "/out/" + room + "-participant.mp4"}},
	})
	require.NoError(t, err)

	for _, id := range []string{trackInfo.EgressId, compInfo.EgressId, partInfo.EgressId} {
		waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_ACTIVE)
		hooks.wait(t, 10*time.Second, "egress_started "+id, func(e *livekit.WebhookEvent) bool {
			return e.Event == "egress_started" && e.EgressInfo.GetEgressId() == id && e.GetRoom().GetName() == room
		})
		hooks.wait(t, 10*time.Second, "egress_updated "+id, func(e *livekit.WebhookEvent) bool {
			return e.Event == "egress_updated" && e.EgressInfo.GetEgressId() == id &&
				e.EgressInfo.Status == livekit.EgressStatus_EGRESS_ACTIVE
		})
	}

	// listing by room, active only
	list, err := ec.ListEgress(ctx, &livekit.ListEgressRequest{RoomName: room, Active: true})
	require.NoError(t, err)
	require.Len(t, list.Items, 3)

	// the recorders are hidden, but the room shows an active recording
	waitFor(t, 10*time.Second, "active_recording", func() bool {
		rooms, err := rs.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{room}})
		return err == nil && len(rooms.Rooms) == 1 && rooms.Rooms[0].ActiveRecording
	})
	require.Len(t, pub.GetRemoteParticipants(), 0, "egress participants are hidden")

	// layout change goes to the composite recorder's participant metadata
	_, err = ec.UpdateLayout(ctx, &livekit.UpdateLayoutRequest{EgressId: compInfo.EgressId, Layout: "speaker"})
	require.NoError(t, err)

	time.Sleep(6 * time.Second)
	for _, id := range []string{trackInfo.EgressId, compInfo.EgressId, partInfo.EgressId} {
		info, err := ec.StopEgress(ctx, &livekit.StopEgressRequest{EgressId: id})
		require.NoError(t, err, id)
		require.Contains(t, []livekit.EgressStatus{livekit.EgressStatus_EGRESS_ENDING, livekit.EgressStatus_EGRESS_COMPLETE}, info.Status)
	}
	for _, id := range []string{trackInfo.EgressId, compInfo.EgressId, partInfo.EgressId} {
		info := waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_COMPLETE, livekit.EgressStatus_EGRESS_FAILED)
		require.Equal(t, livekit.EgressStatus_EGRESS_COMPLETE, info.Status, info.Error)
		ended := hooks.wait(t, 10*time.Second, "egress_ended "+id, func(e *livekit.WebhookEvent) bool {
			return e.Event == "egress_ended" && e.EgressInfo.GetEgressId() == id
		})
		require.Equal(t, livekit.EgressStatus_EGRESS_COMPLETE, ended.EgressInfo.Status)
		require.NotZero(t, ended.EgressInfo.EndedAt)
	}

	// stopping an ended egress is a failed precondition
	_, err = ec.StopEgress(ctx, &livekit.StopEgressRequest{EgressId: trackInfo.EgressId})
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.FailedPrecondition, te.Code(), te.Msg())

	// the recordings
	trackFile := filepath.Join(out, room+"-track-"+audio.SID()+".ogg")
	require.Greater(t, probeDuration(t, trackFile), 3.0, trackFile)
	require.Equal(t, "audio", probeStreams(t, trackFile))
	comp := filepath.Join(out, room+"-composite.mp4")
	require.Greater(t, probeDuration(t, comp), 3.0)
	require.Contains(t, probeStreams(t, comp), "video")
	part := filepath.Join(out, room+"-participant.mp4")
	require.Greater(t, probeDuration(t, part), 3.0)
	require.Equal(t, "video,audio", sortStreams(probeStreams(t, part)))
	_ = video

	// recorders left: no active recording any more
	waitFor(t, 20*time.Second, "active_recording cleared", func() bool {
		rooms, err := rs.ListRooms(ctx, &livekit.ListRoomsRequest{Names: []string{room}})
		return err == nil && len(rooms.Rooms) == 1 && !rooms.Rooms[0].ActiveRecording
	})
}

func sortStreams(s string) string {
	if strings.Contains(s, "video") && strings.Contains(s, "audio") {
		return "video,audio"
	}
	return s
}

// Auto egress from the room configuration: a track egress for every
// published track.
func TestAutoTrackEgress(t *testing.T) {
	requireService(t, "egress")
	out := egressOut(t)
	media := os.Getenv("MEDIA_DIR")
	hooks := startHooks(t)
	ctx := context.Background()
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	ec := lksdk.NewEgressClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("auto-%d", time.Now().UnixNano())
	_, err := rs.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: room, Egress: &livekit.RoomEgress{
		Tracks: &livekit.AutoTrackEgress{Filepath: "/out/" + room + "-auto.ogg"},
	}})
	require.NoError(t, err)
	pub := connect(t, room, "bob")
	_, audio := publishMedia(t, pub, "", filepath.Join(media, "audio.ogg"))
	started := hooks.wait(t, 60*time.Second, "auto egress_started", func(e *livekit.WebhookEvent) bool {
		return e.Event == "egress_started" && e.GetRoom().GetName() == room
	})
	require.Equal(t, audio.SID(), started.EgressInfo.GetTrack().GetTrackId())
	id := started.EgressInfo.EgressId
	waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_ACTIVE)
	time.Sleep(4 * time.Second)
	_, err = ec.StopEgress(ctx, &livekit.StopEgressRequest{EgressId: id})
	require.NoError(t, err)
	info := waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_COMPLETE, livekit.EgressStatus_EGRESS_FAILED)
	require.Equal(t, livekit.EgressStatus_EGRESS_COMPLETE, info.Status, info.Error)
	f := filepath.Join(out, room+"-auto-"+audio.SID()+".ogg")
	require.Greater(t, probeDuration(t, f), 2.0)
}

// Auto participant egress (CreateRoom `egress.participant`) on a participant's
// first publication.
func TestAutoParticipantEgress(t *testing.T) {
	requireService(t, "egress")
	out := egressOut(t)
	media := os.Getenv("MEDIA_DIR")
	hooks := startHooks(t)
	ctx := context.Background()
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	ec := lksdk.NewEgressClient(host, apiKey, apiSecret)
	room := fmt.Sprintf("autop-%d", time.Now().UnixNano())
	_, err := rs.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: room, Egress: &livekit.RoomEgress{
		Participant: &livekit.AutoParticipantEgress{FileOutputs: []*livekit.EncodedFileOutput{
			{FileType: livekit.EncodedFileType_MP4, Filepath: "/out/" + room + "-{publisher_identity}.mp4"},
		}},
	}})
	require.NoError(t, err)
	pub := connect(t, room, "carol")
	publishMedia(t, pub, filepath.Join(media, "video.ivf"), filepath.Join(media, "audio.ogg"))
	started := hooks.wait(t, 60*time.Second, "participant egress_started", func(e *livekit.WebhookEvent) bool {
		return e.Event == "egress_started" && e.GetRoom().GetName() == room
	})
	require.Equal(t, "carol", started.EgressInfo.GetParticipant().GetIdentity())
	id := started.EgressInfo.EgressId
	waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_ACTIVE)
	time.Sleep(4 * time.Second)
	_, err = ec.StopEgress(ctx, &livekit.StopEgressRequest{EgressId: id})
	require.NoError(t, err)
	info := waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_COMPLETE, livekit.EgressStatus_EGRESS_FAILED)
	require.Equal(t, livekit.EgressStatus_EGRESS_COMPLETE, info.Status, info.Error)
	require.Greater(t, probeDuration(t, filepath.Join(out, room+"-carol.mp4")), 2.0)
	// one participant egress per identity, however many tracks it publishes
	list, err := ec.ListEgress(ctx, &livekit.ListEgressRequest{RoomName: room})
	require.NoError(t, err)
	require.Len(t, list.Items, 1)
}

// Room composite egress from the room config: started (synchronously) by
// CreateRoom, and by the first join with a token carrying the config.
func TestRoomCompositeFromConfig(t *testing.T) {
	requireService(t, "egress")
	out := egressOut(t)
	media := os.Getenv("MEDIA_DIR")
	ctx := context.Background()
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	ec := lksdk.NewEgressClient(host, apiKey, apiSecret)
	composite := func(room string) *livekit.RoomCompositeEgressRequest {
		return &livekit.RoomCompositeEgressRequest{AudioOnly: true,
			FileOutputs: []*livekit.EncodedFileOutput{{FileType: livekit.EncodedFileType_OGG, Filepath: "/out/" + room + "-composite.ogg"}}}
	}
	stopAndCheck := func(room string) {
		list, err := ec.ListEgress(ctx, &livekit.ListEgressRequest{RoomName: room})
		require.NoError(t, err)
		require.Len(t, list.Items, 1, "the composite egress is recorded when the room starts")
		id := list.Items[0].EgressId
		require.Equal(t, room, list.Items[0].GetRoomComposite().GetRoomName())
		waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_ACTIVE)
		time.Sleep(4 * time.Second)
		_, err = ec.StopEgress(ctx, &livekit.StopEgressRequest{EgressId: id})
		require.NoError(t, err)
		info := waitEgress(t, ec, id, 60*time.Second, livekit.EgressStatus_EGRESS_COMPLETE, livekit.EgressStatus_EGRESS_FAILED)
		require.Equal(t, livekit.EgressStatus_EGRESS_COMPLETE, info.Status, info.Error)
		require.Greater(t, probeDuration(t, filepath.Join(out, room+"-composite.ogg")), 2.0)
	}

	// CreateRoom
	room1 := fmt.Sprintf("rcc-%d", time.Now().UnixNano())
	_, err := rs.CreateRoom(ctx, &livekit.CreateRoomRequest{Name: room1, Egress: &livekit.RoomEgress{Room: composite(room1)}})
	require.NoError(t, err)
	p1 := connect(t, room1, "dave")
	publishMedia(t, p1, "", filepath.Join(media, "audio.ogg"))
	stopAndCheck(room1)

	// token room config
	room2 := fmt.Sprintf("rct-%d", time.Now().UnixNano())
	at := auth.NewAccessToken(apiKey, apiSecret).SetIdentity("erin").
		SetVideoGrant(&auth.VideoGrant{RoomJoin: true, Room: room2}).
		SetRoomConfig(&livekit.RoomConfiguration{Egress: &livekit.RoomEgress{Room: composite(room2)}})
	tok, err := at.ToJWT()
	require.NoError(t, err)
	p2, err := lksdk.ConnectToRoomWithToken(wsHost, tok, lksdk.NewRoomCallback())
	require.NoError(t, err)
	t.Cleanup(p2.Disconnect)
	publishMedia(t, p2, "", filepath.Join(media, "audio.ogg"))
	stopAndCheck(room2)
}
