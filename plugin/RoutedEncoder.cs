using System.Diagnostics;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc.Controllers;
using MediaBrowser.Controller.MediaEncoding;
using MediaBrowser.Model.Drawing;
using MediaBrowser.Model.Dto;
using MediaBrowser.Model.Entities;
using MediaBrowser.Model.MediaInfo;

namespace Jellyfin.Plugin.RemoteTranscode;

internal sealed class RoutedEncoder(IMediaEncoder inner, IHttpContextAccessor? context) : IMediaEncoder
{
    private string? SubtitlePath { get; init; }

    internal static RoutedEncoder ForExtraction(IMediaEncoder inner, string path)
        => new(inner, null) { SubtitlePath = path };

    // Jellyfin checks SupportsEncoder before assembling bitrate, GOP and
    // filter arguments. Only override that check for the dynamic HLS route.
    private bool RemoteVideoRequest => Plugin.Instance?.Configuration.Enabled == true &&
        context?.HttpContext?.GetEndpoint()?.Metadata.GetMetadata<ControllerActionDescriptor>() is
            { ControllerName: "DynamicHls", ActionName: "GetHlsVideoSegment" };

    internal AsyncLocal<bool> Remote { get; } = new();

    public string EncoderPath
    {
        get
        {
            if (SubtitlePath is null)
            {
                return Remote.Value ? Plugin.Bridge : inner.EncoderPath;
            }

            return Plugin.Instance?.Configuration is { Enabled: true, UseSubtitleFFmpeg: true }
                ? SubtitlePath : inner.EncoderPath;
        }
    }

    public string ProbePath => inner.ProbePath;
    public Version EncoderVersion => inner.EncoderVersion;
    public bool IsPkeyPauseSupported => inner.IsPkeyPauseSupported;
    public bool IsVaapiDeviceAmd => inner.IsVaapiDeviceAmd;
    public bool IsVaapiDeviceInteliHD => inner.IsVaapiDeviceInteliHD;
    public bool IsVaapiDeviceInteli965 => inner.IsVaapiDeviceInteli965;
    public bool IsVaapiDeviceSupportVulkanDrmModifier => inner.IsVaapiDeviceSupportVulkanDrmModifier;
    public bool IsVaapiDeviceSupportVulkanDrmInterop => inner.IsVaapiDeviceSupportVulkanDrmInterop;
    public bool IsVideoToolboxAv1DecodeAvailable => inner.IsVideoToolboxAv1DecodeAvailable;
    public bool SupportsEncoder(string encoder)
    {
        if (RemoteVideoRequest)
        {
            // GetH26xOrAv1Encoder already selected the backend from the dashboard.
            if (encoder.StartsWith("h264_", StringComparison.Ordinal)
                || encoder.StartsWith("hevc_", StringComparison.Ordinal)
                || encoder.StartsWith("av1_", StringComparison.Ordinal))
            {
                return true;
            }

            // Avoid binding AAC to the server's Apple-only AudioToolbox.
            if (encoder is "aac_at" or "libfdk_aac")
            {
                return false;
            }
        }

        return inner.SupportsEncoder(encoder);
    }

    public bool SupportsDecoder(string decoder)
        => inner.SupportsDecoder(decoder);
    public bool SupportsHwaccel(string hwaccel)
        => inner.SupportsHwaccel(hwaccel);
    public bool SupportsFilter(string filter)
        => inner.SupportsFilter(filter);
    public bool SupportsFilterWithOption(FilterOptionType option)
        => inner.SupportsFilterWithOption(option);
    public bool SupportsBitStreamFilterWithOption(BitStreamFilterOptionType option)
        => inner.SupportsBitStreamFilterWithOption(option);
    public Task<string> ExtractAudioImage(string path, int? imageStreamIndex, CancellationToken cancellationToken)
        => inner.ExtractAudioImage(path, imageStreamIndex, cancellationToken);
    public Task<string> ExtractVideoImage(string inputFile, string container, MediaSourceInfo mediaSource,
        MediaStream videoStream, Video3DFormat? threedFormat, TimeSpan? offset, CancellationToken cancellationToken)
        => inner.ExtractVideoImage(inputFile, container, mediaSource, videoStream, threedFormat, offset, cancellationToken);
    public Task<string> ExtractVideoImage(string inputFile, string container, MediaSourceInfo mediaSource,
        MediaStream imageStream, int? imageStreamIndex, ImageFormat? targetFormat, CancellationToken cancellationToken)
        => inner.ExtractVideoImage(inputFile, container, mediaSource, imageStream, imageStreamIndex, targetFormat, cancellationToken);
    public Task<string> ExtractVideoImagesOnIntervalAccelerated(
        string inputFile, string container, MediaSourceInfo mediaSource, MediaStream imageStream, int maxWidth,
        TimeSpan interval, bool allowHwAccel, bool enableHwEncoding, int? threads, int? qualityScale,
        ProcessPriorityClass? priority, bool enableKeyFrameOnlyExtraction, EncodingHelper encodingHelper,
        CancellationToken cancellationToken)
        => inner.ExtractVideoImagesOnIntervalAccelerated(inputFile, container, mediaSource, imageStream,
            maxWidth, interval, allowHwAccel, enableHwEncoding, threads, qualityScale, priority,
            enableKeyFrameOnlyExtraction, encodingHelper, cancellationToken);
    public Task<MediaInfo> GetMediaInfo(MediaInfoRequest request, CancellationToken cancellationToken)
        => inner.GetMediaInfo(request, cancellationToken);
    public string GetInputArgument(string inputFile, MediaSourceInfo mediaSource)
        => inner.GetInputArgument(inputFile, mediaSource);
    public string GetInputArgument(IReadOnlyList<string> inputFiles, MediaSourceInfo mediaSource)
        => inner.GetInputArgument(inputFiles, mediaSource);
    public string GetExternalSubtitleInputArgument(string inputFile)
        => inner.GetExternalSubtitleInputArgument(inputFile);
    public string GetTimeParameter(long ticks)
        => inner.GetTimeParameter(ticks);
    public Task ConvertImage(string inputPath, string outputPath)
        => inner.ConvertImage(inputPath, outputPath);
    public string EscapeSubtitleFilterPath(string path)
        => inner.EscapeSubtitleFilterPath(path);
    public bool SetFFmpegPath()
        => inner.SetFFmpegPath();
    public IReadOnlyList<string> GetPrimaryPlaylistVobFiles(string path, uint? titleNumber)
        => inner.GetPrimaryPlaylistVobFiles(path, titleNumber);
    public IReadOnlyList<string> GetPrimaryPlaylistM2tsFiles(string path)
        => inner.GetPrimaryPlaylistM2tsFiles(path);
    public string GetInputPathArgument(EncodingJobInfo state)
        => inner.GetInputPathArgument(state);
    public string GetInputPathArgument(string path, MediaSourceInfo mediaSource)
        => inner.GetInputPathArgument(path, mediaSource);
    public void GenerateConcatConfig(MediaSourceInfo source, string concatFilePath)
        => inner.GenerateConcatConfig(source, concatFilePath);
    public bool CanEncodeToAudioCodec(string codec)
        => inner.CanEncodeToAudioCodec(codec);
    public bool CanEncodeToSubtitleCodec(string codec)
        => inner.CanEncodeToSubtitleCodec(codec);
    public bool CanExtractSubtitles(string codec)
        => inner.CanExtractSubtitles(codec);
}
