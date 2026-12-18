using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.RegularExpressions;
using Jellyfin.Data;
using Jellyfin.Database.Implementations.Enums;
using MediaBrowser.Controller.Dto;
using MediaBrowser.Controller.Entities;
using MediaBrowser.Controller.Entities.TV;
using MediaBrowser.Controller.Library;
using MediaBrowser.Controller.MediaEncoding;
using MediaBrowser.Controller.Session;
using MediaBrowser.Controller.Streaming;
using MediaBrowser.Model.Dto;
using MediaBrowser.Model.Entities;
using MediaBrowser.Model.Library;
using MediaBrowser.Model.MediaInfo;
using Microsoft.Extensions.Logging;

namespace Jellyfin.Plugin.RemoteTranscode;

internal sealed class PredictionService : IDisposable
{
    private sealed record Profile(Guid Item, Guid User, string BeforeInput, string AfterInput, DateTime Created,
        int? SegmentMs, BaseEncodingJobOptions Request, int? VideoIndex, int? VideoRate, int? AudioIndex);
    private readonly ConcurrentDictionary<string, Profile> _profiles = new();
    private readonly QueueCapture _queue;
    private readonly ISessionManager _sessions;
    private readonly ILibraryManager _library;
    private readonly IUserManager _users;
    private readonly IMediaEncoder _encoder;
    private readonly EncodingHelper _encoding;
    private readonly ILogger<PredictionService> _log;
    private readonly CancellationTokenSource _shutdown = new();

    public PredictionService(ISessionManager sessions, ILibraryManager library, IUserManager users,
        IMediaEncoder encoder, EncodingHelper encoding, QueueCapture queue, ILogger<PredictionService> log)
    {
        (_sessions, _library, _users, _encoder, _log) = (sessions, library, users, encoder, log);
        _encoding = encoding;
        _queue = queue;
        sessions.PlaybackProgress += OnProgress;
        sessions.PlaybackStopped += OnStop;
    }

    public void Remember(StreamState state, Guid user, string arguments, int? segmentMs)
    {
        if (user == Guid.Empty || state.Request.PlaySessionId is not { Length: > 0 } session)
        {
            return;
        }

        var input = "-i " + _encoder.GetInputPathArgument(state);
        int index = arguments.IndexOf(input, StringComparison.Ordinal);
        if (index < 0)
        {
            return;
        }

        // A seek on the current item must not seek into the next one.
        var before = Regex.Replace(arguments[..index], @"(?<!\S)-ss\s+\S+\s+", "");
        var after = Regex.Replace(arguments[(index + input.Length)..], @" -start_number \d+ ", " -start_number 0 ");
        var now = DateTime.UtcNow;
        foreach (var pair in _profiles)
        {
            if (now - pair.Value.Created > TimeSpan.FromHours(12))
            {
                _profiles.TryRemove(pair);
            }
        }

        var request = new BaseEncodingJobOptions
        {
            VideoBitRate = state.Request.VideoBitRate,
            VideoCodec = state.OutputVideoCodec,
            Width = state.Request.Width,
            Height = state.Request.Height
        };
        // Some clients follow the source audio rate instead of a fixed target.
        var audio = state.AudioStream;
        var audioIndex = audio?.BitRate is > 0 && audio.BitRate == state.OutputAudioBitrate ? audio.Index : (int?)null;
        _profiles[session] = new Profile(state.Request.Id, user, before, after, now,
            segmentMs, request, state.VideoStream?.Index, state.OutputVideoBitrate, audioIndex);
    }

    private string NextOutput(Profile profile, MediaSourceInfo source)
    {
        // Recompute source-dependent rates, retaining the client's video cap.
        // The worker still requires an exact match on every resulting argument.
        var output = profile.AfterInput;
        var video = source.MediaStreams.FirstOrDefault(s => s.Type == MediaStreamType.Video && s.Index == profile.VideoIndex);
        if (video is not null && profile.VideoRate is > 0 && profile.Request.VideoBitRate is > 0)
        {
            var rate = _encoding.GetVideoBitrateParamValue(profile.Request, video, profile.Request.VideoCodec);
            var old = profile.VideoRate.Value;
            output = output.Replace($" -b:v {old} ", $" -b:v {rate} ", StringComparison.Ordinal)
                .Replace($" -maxrate {old} ", $" -maxrate {rate} ", StringComparison.Ordinal)
                .Replace($" -bufsize {old * 2} ", $" -bufsize {rate * 2} ", StringComparison.Ordinal);
        }

        var audio = source.MediaStreams.FirstOrDefault(s => s.Type == MediaStreamType.Audio && s.Index == profile.AudioIndex);
        if (audio?.BitRate is > 0)
        {
            output = Regex.Replace(output, @" -ab \d+ ", $" -ab {audio.BitRate} ");
        }

        return output;
    }

    private void OnStop(object? sender, PlaybackStopEventArgs e)
    {
        if (e.PlaySessionId is not null)
        {
            _profiles.TryRemove(e.PlaySessionId, out _);
        }
    }

    private void OnProgress(object? sender, PlaybackProgressEventArgs e)
    {
        if (Plugin.Instance?.Configuration is not { Enabled: true, PredictiveTranscode: true, ValidEndpoint: true } config
            || e.IsPaused || e.PlaySessionId is null || e.Item?.RunTimeTicks is not long duration
            || e.PlaybackPositionTicks is not long position || position <= 0 || position >= duration
            || duration - position > TimeSpan.FromSeconds(90).Ticks
            || !_profiles.TryGetValue(e.PlaySessionId, out var profile)
            || profile.Item != e.Item.Id || e.Session?.UserId != profile.User
            || !_profiles.TryRemove(new KeyValuePair<string, Profile>(e.PlaySessionId, profile)))
        {
            return;
        }

        var next = _queue.Next(profile.User, e.PlaySessionId, profile.Item);
        var token = _shutdown.Token;
        _ = Task.Run(() => PredictAsync(config.BridgeArguments(profile.SegmentMs), profile, next, token), token);
    }

    private async Task PredictAsync(string bridgeArguments, Profile profile, Guid? nextId, CancellationToken token)
    {
        try
        {
            var user = _users.GetUserById(profile.User);
            if (user is null || !user.HasPermission(PermissionKind.EnableVideoPlaybackTranscoding)
                || !user.HasPermission(PermissionKind.EnableAudioPlaybackTranscoding))
            {
                return;
            }

            Video? next = null;
            if (nextId.HasValue)
            {
                next = _library.GetItemById<Video>(nextId.Value, user);
            }
            else if (_library.GetItemById<Episode>(profile.Item, user)?.Series is { } series)
            {
                next = series.GetEpisodes(user, new DtoOptions(), false).OfType<Episode>()
                    .SkipWhile(item => item.Id != profile.Item).Skip(1).FirstOrDefault();
            }

            if (next is not { VideoType: VideoType.VideoFile, IsFileProtocol: true }
                || next.Id == profile.Item || next.GetPlayAccess(user) != PlayAccess.Full || !next.IsVisibleStandalone(user)
                || !File.Exists(next.Path))
            {
                return;
            }

            var source = next.GetMediaSources(false).FirstOrDefault(s => s.Path == next.Path
                && s.Protocol == MediaProtocol.File && !s.RequiresOpening && !s.RequiresLooping);
            if (source is null)
            {
                return;
            }

            string input = _encoder.GetInputPathArgument(next.Path, source);
            using var process = new Process
            {
                StartInfo = new ProcessStartInfo(Plugin.Bridge,
                    $"predict {bridgeArguments} {profile.BeforeInput}-i {input}{NextOutput(profile, source)}")
                {
                    UseShellExecute = false,
                    RedirectStandardInput = true,
                    RedirectStandardError = true
                }
            };
            token.ThrowIfCancellationRequested();
            _log.LogInformation("Preparing next video {ItemId}", next.Id);
            process.Start();
            using var stop = token.Register(() => process.StandardInput.Close());
            var log = await process.StandardError.ReadToEndAsync().ConfigureAwait(false);
            await process.WaitForExitAsync().ConfigureAwait(false);
            if (process.ExitCode != 0)
            {
                _log.LogWarning("Prediction skipped for {ItemId}. {Message}", next.Id, log);
            }
        }
        catch (Exception ex) when (ex is not OperationCanceledException)
        {
            _log.LogWarning(ex, "Unable to prepare next video");
        }
    }

    public void Dispose()
    {
        _sessions.PlaybackProgress -= OnProgress;
        _sessions.PlaybackStopped -= OnStop;
        _shutdown.Cancel();
        _shutdown.Dispose();
    }
}
