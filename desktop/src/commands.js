// The allow-list of core commands the renderer may call, with the names of
// their parameters in order. It mirrors `CoreCommands` in ui/src/core/api.ts
// (test/commands.test.js keeps the two in step) and the argument names the
// sidecar expects (core/api dispatch: the TS parameter names).
//
// Commands the core has but the UI does not (grantRole, revokeRole, syncNow)
// are not here, so the renderer cannot reach them.

'use strict';

const COMMANDS = Object.freeze({
  // Identity
  getIdentity: [],
  createIdentity: ['input'],
  getRecoveryChallenge: [],
  checkRecoveryWords: ['answers'],
  getRecoveryWords: [],
  restoreIdentity: ['words', 'input'],
  updateProfile: ['input'],
  signOut: ['words', 'withoutWords'],
  // Servers and channels
  listServers: [],
  listChannels: ['serverId'],
  createChannel: ['serverId', 'input'],
  updateChannel: ['channelId', 'input'],
  // G-14 channel topic
  setChannelTopic: ['channelId', 'topic'],
  deleteChannel: ['channelId'],
  listMembers: ['serverId'],
  createServer: ['input'],
  joinServer: ['link'],
  cancelJoin: ['link'],
  renameServer: ['serverId', 'name'],
  setAgeRestriction: ['serverId', 'ageRestriction'],
  countAgeAffected: ['serverId', 'ageRestriction'],
  // Relay health (#663)
  relayHealth: ['serverId'],
  // G-51 server icon and description
  setServerIcon: ['serverId', 'dataUrl'],
  setServerDescription: ['serverId', 'description'],
  leaveServer: ['serverId'],
  closeServer: ['serverId'],
  getUpdateNeeded: ['serverId', 'cap'],
  createInvite: ['serverId', 'input'],
  // GAP-29 RA-5: a single-use invite for one key (re-admission)
  createPersonalInvite: ['serverId', 'userId', 'input'],
  listInvites: ['serverId'],
  revokeInvite: ['serverId', 'inviteId'],
  // Messages
  getMessageCount: ['channelId'],
  getMessages: ['channelId', 'start', 'end'],
  sendMessage: ['channelId', 'body', 'replyToId'],
  editMessage: ['messageId', 'body'],
  deleteMessage: ['messageId'],
  react: ['messageId', 'emoji', 'on'],
  retryMessage: ['messageId'],
  moveChannel: ['serverId', 'channelId', 'before', 'after'],
  discardMessage: ['messageId'],
  markRead: ['channelId'],
  // Safety
  blockUser: ['userId'],
  listBlocked: [],
  setBlocked: ['userId', 'blocked'],
  kickMember: ['serverId', 'userId'],
  listRemovedMembers: ['serverId'],
  undoKick: ['serverId', 'userId'],
  // G-48: report to the owners (core #515)
  reportContent: ['serverId', 'target', 'reason', 'text'],
  listReports: ['serverId'],
  dismissReport: ['reportId'],
  getReportEvidence: ['reportId'],
  // Device link (device-link-slice.md)
  startDeviceLink: [],
  cancelDeviceLink: [],
  confirmDeviceLink: ['match'],
  ackDeviceNotice: ['at'],
  beginDeviceApproval: ['qrOrCode'],
  confirmDeviceApproval: ['approve'],
  // G-29 typing
  setTyping: ['channelId', 'on'],
  getSettings: [],
  setTypingIndicator: ['on'],
  // G-91: servers coming back after a restore
  getServerRestore: [],
  // G-30: where a linked message is (read-only, local)
  locateMessage: ['serverId', 'channelId', 'messageId'],
  // Voice (#223); voice rooms (0.4.3)
  listVoiceRooms: ['serverId'],
  createVoiceRoom: ['serverId'],
  editVoiceRoom: ['roomId', 'name', 'limit'],
  joinCall: ['channelId'],
  leaveCall: [],
  setMuted: ['muted'],
  setDeafened: ['deafened'],
  sendSignal: ['to', 'kind', 'payload'],
  // G-81 B (#556): the participants with a live LAN WebRTC connection; the core sends B to the rest.
  setCallWebrtcPeers: ['identities'],
  // App
  getStorageUsage: [],
  setStorageLimit: ['bytes'],
  clearCache: [],
  exportDiagnostics: [],
  getAppInfo: [],
  setUpdateChannel: ['channel'],
  setRelayOnly: ['on'],
  // Member relays, slice 1 (#368)
  getMemberRelay: [],
  setMemberRelay: ['setting'],
  setMemberRelayCap: ['mb'],
  setPortMap: ['on'],
  markMemberRelayDisclosureSeen: [],
  restartToUpdate: [],
});

/** Requests the renderer may send: 1 MiB, the sidecar's own line limit. */
const MAX_REQUEST_BYTES = 1024 * 1024;

/**
 * Checks a renderer request and turns positional args into the sidecar's
 * named args. Returns { cmd, args } or { error }.
 */
function toRequest(cmd, args) {
  if (typeof cmd !== 'string' || !Object.prototype.hasOwnProperty.call(COMMANDS, cmd)) return { error: 'not-allowed' };
  if (!Array.isArray(args)) return { error: 'bad-request' };
  const names = COMMANDS[cmd];
  if (args.length > names.length) return { error: 'bad-request' };
  const named = {};
  names.forEach((name, i) => {
    if (args[i] !== undefined) named[name] = args[i];
  });
  let size;
  try {
    size = Buffer.byteLength(JSON.stringify(named));
  } catch {
    return { error: 'bad-request' };
  }
  if (size > MAX_REQUEST_BYTES) return { error: 'too-large' };
  return { cmd, args: named };
}

module.exports = { COMMANDS, MAX_REQUEST_BYTES, toRequest };
