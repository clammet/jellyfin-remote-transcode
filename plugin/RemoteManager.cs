using Jellyfin.Extensions;
using MediaBrowser.Common;
using MediaBrowser.Common.Configuration;
using MediaBrowser.Controller.Configuration;
using MediaBrowser.Controller.MediaEncoding;
using MediaBrowser.Controller.Streaming;
using MediaBrowser.Model.Configuration;
using MediaBrowser.Model.Dlna;
using MediaBrowser.Model.Entities;
using MediaBrowser.Model.MediaInfo;

namespace Jellyfin.Plugin.RemoteTranscode;

internal sealed class RemoteManager(ITranscodeManager native, RoutedEncoder encoder, PredictionService predictions,
    IServerConfigurationManager settings, bool canRoute) : ITranscodeManager
{
    public async Task<TranscodingJob> StartFfMpeg(StreamState state, string outputPath, string commandLineArguments,
        Guid userId, TranscodingJobType transcodingJobType, CancellationTokenSource cancellationTokenSource,
        string? workingDirectory = null)
    {
        var config = Plugin.Instance?.Configuration
            ?? throw new FfmpegException("Remote Transcode configuration is unavailable.");
        if (!config.Enabled)
        {
            encoder.Remote.Value = false;
            return await native.StartFfMpeg(state, outputPath, commandLineArguments, userId,
                transcodingJobType, cancellationTokenSource, workingDirectory).ConfigureAwait(false);
        }

        if (!canRoute)
        {
            throw new FfmpegException("Remote Transcode requires Jellyfin's stock transcode manager. Local transcoding is blocked.");
        }

        if (!config.ValidEndpoint || !File.Exists(Plugin.Bridge)
            || !(config.HasSavedKey || config.HasEnvironmentKey))
        {
            throw new FfmpegException("Remote Transcode requires a worker endpoint, jrt executable and valid JRT_KEY.");
        }

        // Jellyfin serves these tracks separately from the worker's video.
        bool separateSubtitles = state.SubtitleDeliveryMethod == SubtitleDeliveryMethod.Hls
            || (state.SubtitleDeliveryMethod == SubtitleDeliveryMethod.External && state.SubtitleStream?.IsTextSubtitleStream == true);
        bool supported = transcodingJobType == TranscodingJobType.Hls
            && state.InputProtocol == MediaProtocol.File && File.Exists(state.MediaPath)
            && !state.MediaSource.RequiresOpening && !state.MediaSource.RequiresLooping
            && state.VideoType == VideoType.VideoFile
            && state.AudioStream?.IsExternal != true
            && (state.SubtitleStream is null || (separateSubtitles && !state.BaseRequest.AlwaysBurnInSubtitleWhenTranscoding))
            && commandLineArguments.Contains(" -hls_playlist_type vod ", StringComparison.Ordinal)
            && !commandLineArguments.Contains(" -filter_complex ", StringComparison.Ordinal);

        if (!supported)
        {
            throw new FfmpegException("Remote Transcode only accepts single-file VOD HLS jobs. Local transcoding is blocked.");
        }

        commandLineArguments = PrepareHardware(state, settings.GetEncodingOptions(), commandLineArguments);
        // Only dynamic HLS asks for individual segments. Other jobs wait for
        // an actual playlist and cannot consume a cached range.
        int? segmentMs = null;
        if (state.WaitForPath is not null && state.IsOutputVideo)
        {
            // Match DynamicHlsController's fractional frame-rate adjustment.
            double fps = state.TargetFramerate ?? 0;
            var ms = state.SegmentLength * 1000;
            if (EncodingHelper.IsCopyCodec(state.OutputVideoCodec))
            {
                ms = 0; // Remux boundaries depend on the source keyframes.
            }
            else if (fps > 0 && Math.Abs(fps - Math.Floor(fps + 0.001f)) > 0.001)
            {
                ms = (int)Math.Ceiling(ms * (Math.Ceiling(fps) / fps));
            }

            segmentMs = ms;
        }

        // Jellyfin clamps FFmpeg seeks in the last five seconds. The requested
        // segment can still be read from a full encode, but a clamped encode
        // must never populate the normal timeline.
        var bridge = config.BridgeArguments(segmentMs);
        if (config.EnableTranscodeReuse && segmentMs is > 0 && state.RunTimeTicks is > 0
            && state.Request.CurrentRuntimeTicks > Math.Max(0, state.RunTimeTicks.Value - TimeSpan.FromSeconds(5).Ticks))
        {
            bridge += FormattableString.Invariant($" --clamped-seek {state.Request.CurrentRuntimeTicks / TimeSpan.TicksPerMillisecond}");
        }

        var args = $"bridge {bridge} {commandLineArguments}";
        encoder.Remote.Value = true;
        var job = await native.StartFfMpeg(state, outputPath, args, userId, transcodingJobType,
            cancellationTokenSource, workingDirectory).ConfigureAwait(false);

        if (config.PredictiveTranscode && state.IsInputVideo)
        {
            predictions.Remember(state, userId, commandLineArguments, segmentMs);
        }

        return job;
    }

    private string PrepareHardware(StreamState state, EncodingOptions options, string args)
    {
        var backend = options.HardwareAccelerationType;
        if (backend == HardwareAccelerationType.none || !state.IsOutputVideo || state.VideoStream is null
            || EncodingHelper.IsCopyCodec(state.OutputVideoCodec))
        {
            return args;
        }

        // Restrict checks to generated arguments outside the quoted media path.
        var input = "-i " + encoder.GetInputPathArgument(state);
        var index = args.IndexOf(input, StringComparison.Ordinal);
        if (index < 0)
        {
            throw new FfmpegException("Cannot locate the remote input in Jellyfin's command.");
        }

        var output = args[(index + input.Length)..];
        if (options.EnableHardwareEncoding)
        {
            var codec = state.OutputVideoCodec.ToLowerInvariant();
            if (codec == "h265")
            {
                codec = "hevc";
            }
            if (!output.Contains($" -codec:v:0 {codec}_{backend} ", StringComparison.Ordinal))
            {
                throw new FfmpegException($"Jellyfin did not select the requested {codec}_{backend} encoder.");
            }
        }

        // Jellyfin also gates input devices by server OS. Keep a native device
        // pipeline when present. Otherwise decode to system memory on the worker
        // so the generated software filters can feed the selected encoder.
        var prefix = args[..index];
        if (prefix.Contains("-hwaccel ", StringComparison.Ordinal)
            || prefix.Contains("-init_hw_device ", StringComparison.Ordinal))
        {
            return args;
        }

        var source = state.VideoStream.Codec;
        var decode = options.HardwareDecodingCodecs.Contains(source, StringComparer.OrdinalIgnoreCase)
            && (EncodingHelper.GetVideoColorBitDepth(state) < 10 || source switch
            {
                "hevc" or "h265" => options.EnableDecodingColorDepth10Hevc,
                "vp9" => options.EnableDecodingColorDepth10Vp9,
                "av1" => true,
                _ => false
            });
        if (!decode && !options.EnableHardwareEncoding)
        {
            return args;
        }

        var device = backend switch
        {
            HardwareAccelerationType.vaapi => $"-init_hw_device \"vaapi=va:{options.VaapiDevice.EscapeProcessArgument()}\" -filter_hw_device va ",
            HardwareAccelerationType.qsv when !string.IsNullOrEmpty(options.QsvDevice) =>
                $"-init_hw_device \"qsv=qs:hw,child_device={options.QsvDevice.EscapeProcessArgument()}\" -filter_hw_device qs ",
            HardwareAccelerationType.videotoolbox => "-init_hw_device videotoolbox=vt ",
            _ => string.Empty
        };
        var accelerator = backend switch
        {
            HardwareAccelerationType.nvenc => "cuda",
            HardwareAccelerationType.videotoolbox => "videotoolbox",
            HardwareAccelerationType.qsv => "qsv",
            HardwareAccelerationType.vaapi => "vaapi",
            HardwareAccelerationType.rkmpp => "rkmpp",
            _ => null
        };
        if (decode && accelerator is not null)
        {
            device += $"-hwaccel {accelerator} ";
        }

        return args.Insert(index, device);
    }

    public TranscodingJob? GetTranscodingJob(string playSessionId) => native.GetTranscodingJob(playSessionId);
    public TranscodingJob? GetTranscodingJob(string path, TranscodingJobType type) => native.GetTranscodingJob(path, type);
    public void PingTranscodingJob(string playSessionId, bool? isUserPaused) => native.PingTranscodingJob(playSessionId, isUserPaused);
    public Task KillTranscodingJobs(string deviceId, string? playSessionId, Func<string, bool> deleteFiles)
        => native.KillTranscodingJobs(deviceId, playSessionId, deleteFiles);
    public void ReportTranscodingProgress(TranscodingJob job, StreamState state, TimeSpan? transcodingPosition,
        float? framerate, double? percentComplete, long? bytesTranscoded, int? bitRate)
        => native.ReportTranscodingProgress(job, state, transcodingPosition, framerate, percentComplete, bytesTranscoded, bitRate);
    public TranscodingJob? OnTranscodeBeginRequest(string path, TranscodingJobType type) => native.OnTranscodeBeginRequest(path, type);
    public void OnTranscodeEndRequest(TranscodingJob job) => native.OnTranscodeEndRequest(job);
    public ValueTask<IDisposable> LockAsync(string outputPath, CancellationToken cancellationToken)
        => native.LockAsync(outputPath, cancellationToken);
}
