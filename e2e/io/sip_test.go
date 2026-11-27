package io

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/pion/webrtc/v4"
	"github.com/stretchr/testify/require"
	"github.com/twitchtv/twirp"
	"google.golang.org/protobuf/types/known/durationpb"
)

// A loopback through one livekit/sip worker: an outbound call whose trunk
// points back at the worker arrives as an inbound call, which the server
// routes with its inbound trunk and dispatch rule into a second room.
func TestSIPLoopback(t *testing.T) {
	requireService(t, "sip")
	media := os.Getenv("MEDIA_DIR")
	ctx := context.Background()
	sc := lksdk.NewSIPClient(host, apiKey, apiSecret)
	ts := time.Now().UnixNano()
	roomOut := fmt.Sprintf("sip-out-%d", ts)
	roomIn := fmt.Sprintf("sip-in-%d", ts)
	callerNum, calleeNum := fmt.Sprintf("+1555%07d", ts%10000000), fmt.Sprintf("+1666%07d", ts%10000000)

	requireUnauthenticated(t, "/twirp/livekit.SIP/ListSIPInboundTrunk", &auth.VideoGrant{RoomAdmin: true})

	out, err := sc.CreateSIPOutboundTrunk(ctx, &livekit.CreateSIPOutboundTrunkRequest{Trunk: &livekit.SIPOutboundTrunkInfo{
		Name: "loop-out", Address: "127.0.0.1:5060", Numbers: []string{callerNum},
	}})
	require.NoError(t, err)
	in, err := sc.CreateSIPInboundTrunk(ctx, &livekit.CreateSIPInboundTrunkRequest{Trunk: &livekit.SIPInboundTrunkInfo{
		Name: "loop-in", Numbers: []string{calleeNum}, AllowedAddresses: []string{"127.0.0.1/32"},
	}})
	require.NoError(t, err)
	t.Cleanup(func() {
		sc.DeleteSIPTrunk(ctx, &livekit.DeleteSIPTrunkRequest{SipTrunkId: out.SipTrunkId})
		sc.DeleteSIPTrunk(ctx, &livekit.DeleteSIPTrunkRequest{SipTrunkId: in.SipTrunkId})
	})

	// validation: same number without AllowedNumbers conflicts; security fields required
	_, err = sc.CreateSIPInboundTrunk(ctx, &livekit.CreateSIPInboundTrunkRequest{Trunk: &livekit.SIPInboundTrunkInfo{
		Name: "dup", Numbers: []string{calleeNum},
	}})
	var te twirp.Error
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.InvalidArgument, te.Code(), te.Msg())
	_, err = sc.CreateSIPInboundTrunk(ctx, &livekit.CreateSIPInboundTrunkRequest{Trunk: &livekit.SIPInboundTrunkInfo{Name: "open"}})
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.InvalidArgument, te.Code(), te.Msg())

	rule, err := sc.CreateSIPDispatchRule(ctx, &livekit.CreateSIPDispatchRuleRequest{DispatchRule: &livekit.SIPDispatchRuleInfo{
		Name: "loop-rule", TrunkIds: []string{in.SipTrunkId}, Attributes: map[string]string{"via": "rule"},
		Rule: &livekit.SIPDispatchRule{Rule: &livekit.SIPDispatchRule_DispatchRuleDirect{
			DispatchRuleDirect: &livekit.SIPDispatchRuleDirect{RoomName: roomIn},
		}},
	}})
	require.NoError(t, err)
	t.Cleanup(func() {
		sc.DeleteSIPDispatchRule(ctx, &livekit.DeleteSIPDispatchRuleRequest{SipDispatchRuleId: rule.SipDispatchRuleId})
	})
	_, err = sc.CreateSIPDispatchRule(ctx, &livekit.CreateSIPDispatchRuleRequest{DispatchRule: &livekit.SIPDispatchRuleInfo{
		TrunkIds: []string{in.SipTrunkId},
		Rule:     &livekit.SIPDispatchRule{Rule: &livekit.SIPDispatchRule_DispatchRuleDirect{DispatchRuleDirect: &livekit.SIPDispatchRuleDirect{RoomName: "other"}}},
	}})
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.InvalidArgument, te.Code(), te.Msg())

	// lookups
	gi, err := sc.GetSIPInboundTrunksByIDs(ctx, []string{in.SipTrunkId})
	require.NoError(t, err)
	require.Len(t, gi, 1)
	require.Equal(t, []string{calleeNum}, gi[0].Numbers)
	li, err := sc.ListSIPInboundTrunk(ctx, &livekit.ListSIPInboundTrunkRequest{Numbers: []string{calleeNum}})
	require.NoError(t, err)
	require.Len(t, li.Items, 1)
	lr, err := sc.ListSIPDispatchRule(ctx, &livekit.ListSIPDispatchRuleRequest{TrunkIds: []string{in.SipTrunkId}})
	require.NoError(t, err)
	require.Len(t, lr.Items, 1)
	_, err = sc.UpdateSIPOutboundTrunk(ctx, &livekit.UpdateSIPOutboundTrunkRequest{SipTrunkId: "ST_missing",
		Action: &livekit.UpdateSIPOutboundTrunkRequest_Update{Update: &livekit.SIPOutboundTrunkUpdate{Name: ptr("x")}}})
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.NotFound, te.Code())
	up, err := sc.UpdateSIPOutboundTrunk(ctx, &livekit.UpdateSIPOutboundTrunkRequest{SipTrunkId: out.SipTrunkId,
		Action: &livekit.UpdateSIPOutboundTrunkRequest_Update{Update: &livekit.SIPOutboundTrunkUpdate{Name: ptr("loop-out-2")}}})
	require.NoError(t, err)
	require.Equal(t, "loop-out-2", up.Name)

	// room in: a listener for the inbound leg's audio and DTMF
	var (
		mu     sync.Mutex
		digits []string
		audio  int
	)
	cbIn := lksdk.NewRoomCallback()
	cbIn.ParticipantCallback.OnTrackSubscribed = func(track *webrtc.TrackRemote, _ *lksdk.RemoteTrackPublication, _ *lksdk.RemoteParticipant) {
		go func() {
			for {
				if _, _, err := track.ReadRTP(); err != nil {
					return
				}
				mu.Lock()
				audio++
				mu.Unlock()
			}
		}()
	}
	cbIn.ParticipantCallback.OnDataPacket = func(p lksdk.DataPacket, _ lksdk.DataReceiveParams) {
		if d, ok := p.(*livekit.SipDTMF); ok {
			mu.Lock()
			digits = append(digits, d.Digit)
			mu.Unlock()
		}
	}
	listener, err := lksdk.ConnectToRoom(wsHost, lksdk.ConnectInfo{APIKey: apiKey, APISecret: apiSecret, RoomName: roomIn, ParticipantIdentity: "listener"}, cbIn)
	require.NoError(t, err)
	t.Cleanup(listener.Disconnect)
	// the inbound call is answered once its participant has something to subscribe to
	publishMedia(t, listener, "", filepath.Join(media, "audio.ogg"))

	// room out: alice talks to the callee
	alice := connect(t, roomOut, "alice")
	publishMedia(t, alice, "", filepath.Join(media, "audio.ogg"))

	call, err := sc.CreateSIPParticipant(ctx, &livekit.CreateSIPParticipantRequest{
		SipTrunkId: out.SipTrunkId, SipCallTo: calleeNum, RoomName: roomOut,
		ParticipantIdentity: "callee", ParticipantName: "Callee", ParticipantAttributes: map[string]string{"team": "e2e"},
		WaitUntilAnswered: true,
	})
	require.NoError(t, err)
	require.Equal(t, "callee", call.ParticipantIdentity)
	require.Equal(t, roomOut, call.RoomName)
	require.NotEmpty(t, call.SipCallId)

	// outbound leg in room out
	var callee *lksdk.RemoteParticipant
	waitFor(t, 20*time.Second, "outbound SIP participant", func() bool {
		callee = alice.GetParticipantByIdentity("callee")
		return callee != nil
	})
	require.Equal(t, livekit.ParticipantInfo_SIP, livekit.ParticipantInfo_Kind(callee.Kind()))
	attrs := callee.Attributes()
	require.Equal(t, call.SipCallId, attrs["sip.callID"])
	require.Equal(t, out.SipTrunkId, attrs["sip.trunkID"])
	require.Equal(t, calleeNum, attrs["sip.phoneNumber"])
	require.Equal(t, callerNum, attrs["sip.trunkPhoneNumber"])
	require.Equal(t, "e2e", attrs["team"])

	// inbound leg, routed by the dispatch rule
	var caller *lksdk.RemoteParticipant
	waitFor(t, 20*time.Second, "inbound SIP participant", func() bool {
		caller = listener.GetParticipantByIdentity("sip_" + callerNum)
		return caller != nil
	})
	require.Equal(t, livekit.ParticipantInfo_SIP, livekit.ParticipantInfo_Kind(caller.Kind()))
	ia := caller.Attributes()
	require.Equal(t, in.SipTrunkId, ia["sip.trunkID"])
	require.Equal(t, rule.SipDispatchRuleId, ia["sip.ruleID"])
	require.Equal(t, callerNum, ia["sip.phoneNumber"])
	require.Equal(t, "rule", ia["via"])

	// alice's audio crosses SIP into the other room
	waitFor(t, 20*time.Second, "audio through SIP", func() bool {
		mu.Lock()
		defer mu.Unlock()
		return audio > 50
	})
	// DTMF from room out reaches room in
	waitFor(t, 20*time.Second, "DTMF through SIP", func() bool {
		_ = alice.LocalParticipant.PublishDataPacket(&livekit.SipDTMF{Code: 5, Digit: "5"}, lksdk.WithDataPublishReliable(true))
		time.Sleep(300 * time.Millisecond)
		mu.Lock()
		defer mu.Unlock()
		for _, d := range digits {
			if d == "5" {
				return true
			}
		}
		return false
	})

	// transfers need a SIP participant
	_, err = sc.TransferSIPParticipant(ctx, &livekit.TransferSIPParticipantRequest{
		RoomName: roomOut, ParticipantIdentity: "alice", TransferTo: "tel:+19990000000",
	})
	require.ErrorAs(t, err, &te)
	require.Equal(t, twirp.InvalidArgument, te.Code(), te.Msg())
	// a REFER on the live call: the result comes from the SIP service
	tr, err := sc.TransferSIPParticipant(ctx, &livekit.TransferSIPParticipantRequest{
		RoomName: roomOut, ParticipantIdentity: "callee", TransferTo: "tel:+19990000000",
		RingingTimeout: durationpb.New(3 * time.Second),
	})
	t.Logf("transfer result: %v err=%v", tr, err)
	require.Error(t, err, "the far end of the loopback refuses REFER")
	require.NotNil(t, lksdk.SIPStatusFrom(err), "the SIP status travels back in the Twirp error")

	// hanging up one side ends the other
	rs := lksdk.NewRoomServiceClient(host, apiKey, apiSecret)
	_, err = rs.RemoveParticipant(ctx, &livekit.RoomParticipantIdentity{Room: roomOut, Identity: "callee"})
	require.NoError(t, err)
	waitFor(t, 20*time.Second, "inbound leg hung up", func() bool {
		return listener.GetParticipantByIdentity("sip_"+callerNum) == nil
	})
}

// A call nobody routes fails with the callee's SIP status.
func TestSIPRejected(t *testing.T) {
	requireService(t, "sip")
	ctx := context.Background()
	sc := lksdk.NewSIPClient(host, apiKey, apiSecret)
	ts := time.Now().UnixNano()
	out, err := sc.CreateSIPOutboundTrunk(ctx, &livekit.CreateSIPOutboundTrunkRequest{Trunk: &livekit.SIPOutboundTrunkInfo{
		Name: "rej-out", Address: "127.0.0.1:5060", Numbers: []string{fmt.Sprintf("+1777%07d", ts%10000000)},
	}})
	require.NoError(t, err)
	t.Cleanup(func() { sc.DeleteSIPTrunk(ctx, &livekit.DeleteSIPTrunkRequest{SipTrunkId: out.SipTrunkId}) })
	_, err = sc.CreateSIPParticipant(ctx, &livekit.CreateSIPParticipantRequest{
		SipTrunkId: out.SipTrunkId, SipCallTo: "+18880000000", RoomName: fmt.Sprintf("sip-rej-%d", ts), WaitUntilAnswered: true,
	})
	require.Error(t, err)
	st := lksdk.SIPStatusFrom(err)
	require.NotNil(t, st, "SIP status should be recoverable: %v", err)
	t.Logf("rejected with %v (%v)", st.Code, err)
}

func ptr[T any](v T) *T { return &v }
