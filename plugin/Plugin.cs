using System.Runtime.InteropServices;
using System.Xml.Serialization;
using Jellyfin.Extensions;
using MediaBrowser.Common.Configuration;
using MediaBrowser.Common.Plugins;
using MediaBrowser.Controller;
using MediaBrowser.Controller.MediaEncoding;
using MediaBrowser.Controller.Plugins;
using MediaBrowser.Model.Plugins;
using MediaBrowser.Model.Serialization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.DependencyInjection.Extensions;

namespace Jellyfin.Plugin.RemoteTranscode;

public sealed class Configuration : BasePluginConfiguration
{
    public bool Enabled { get; set; }
    public bool UseSubtitleFFmpeg { get; set; }
    public bool SimplifyAssEffects { get; set; }
    // Existing installations with simplification enabled still apply it to all devices.
    public bool SimplifyAssSelectedOnly { get; set; }
    public string[] SimplifyAssDeviceIds { get; set; } = [];
    [XmlIgnore]
    public bool SubtitleFFmpegAvailable => File.Exists(Plugin.SubtitleFFmpeg);
    public bool PredictiveTranscode { get; set; }
    public bool EnableTranscodeReuse { get; set; } = true;
    public int MaxCacheSizeGiB { get; set; } = 4;
    public int CacheRetentionMinutes { get; set; } = 1440;
    public string Worker { get; set; } = "127.0.0.1:9876";

    // Only accept the secret on update. Never serialize it into XML or return it to the client.
    [XmlIgnore]
    public string? JrtKey { internal get; set; }
    [XmlIgnore]
    public bool ClearJrtKey { internal get; set; }
    [XmlIgnore]
    public bool HasSavedKey => File.Exists(Plugin.Instance?.KeyPath);
    [XmlIgnore]
    public bool HasEnvironmentKey => ValidKey(Environment.GetEnvironmentVariable("JRT_KEY"));
    [XmlIgnore]
    public string? PluginVersion => Plugin.Instance?.Version.ToString();

    internal static bool ValidKey(string? key) => key is { Length: 64 } && key.All(Uri.IsHexDigit);

    // Jellyfin logs the whole command and owns the playback process environment.
    internal string BridgeArguments(int? segmentMs)
    {
        var cache = EnableTranscodeReuse && segmentMs is >= 0 && MaxCacheSizeGiB > 0 && CacheRetentionMinutes > 0
            ? FormattableString.Invariant($" --cache {segmentMs} {MaxCacheSizeGiB} {CacheRetentionMinutes}")
            : string.Empty;
        return EndpointArguments + cache;
    }

    private string EndpointArguments => HasSavedKey
        ? $"{Worker} --key-file \"{Plugin.Instance!.KeyPath.EscapeProcessArgument()}\""
        : Worker;

    internal bool ValidEndpoint =>
        Uri.TryCreate("tcp://" + Worker, UriKind.Absolute, out var address)
        && address.Port > 0 && address.HostNameType is UriHostNameType.Dns or UriHostNameType.IPv4 or UriHostNameType.IPv6
        && string.Equals(Worker, address.Authority, StringComparison.OrdinalIgnoreCase);
}

public sealed class Plugin : BasePlugin<Configuration>, IHasWebPages, IHasEmbeddedImage
{
    public Plugin(IApplicationPaths paths, IXmlSerializer serializer, IPluginManager plugins) : base(paths, serializer)
    {
        Instance = this;
        // Jellyfin 12.4 only registers embedded images automatically for built-in plugins.
        if (plugins.Plugins.FirstOrDefault(p => p.DllFiles.Contains(AssemblyFilePath)) is { } local)
        {
            local.Manifest.ImageResourceName = ImageResourceName;
        }
    }

    public string ImageResourceName => "RemoteTranscode.svg";
    internal static Plugin? Instance { get; private set; }
    internal static string Bridge { get; } = FindBridge();
    internal static string? SubtitleFFmpeg { get; } = FindSubtitleFFmpeg();
    internal string KeyPath => Path.ChangeExtension(ConfigurationFilePath, ".key");

    public override void UpdateConfiguration(BasePluginConfiguration configuration)
    {
        var config = (Configuration)configuration;
        if (config.MaxCacheSizeGiB < 1 || config.CacheRetentionMinutes < 1)
        {
            throw new ArgumentException("Cache size and retention must be positive whole numbers.");
        }

        var key = config.JrtKey?.Trim();
        if (!string.IsNullOrEmpty(key))
        {
            SaveKey(key);
        }
        else if (config.ClearJrtKey)
        {
            File.Delete(KeyPath);
        }

        config.JrtKey = null;
        config.ClearJrtKey = false;
        base.UpdateConfiguration(config);
    }

    private void SaveKey(string key)
    {
        if (!Configuration.ValidKey(key))
        {
            throw new ArgumentException("The JRT key must contain 64 hexadecimal characters.");
        }
        if (OperatingSystem.IsWindows())
        {
            throw new PlatformNotSupportedException("Remote Transcode requires Linux or macOS.");
        }

        // Replace atomically so a concurrent bridge never reads a partial key.
        var directory = ApplicationPaths.PluginConfigurationsPath;
        Directory.CreateDirectory(directory);
        var temp = Path.Combine(directory, Path.GetRandomFileName());
        var file = new FileStream(temp, new FileStreamOptions
        {
            Mode = FileMode.CreateNew,
            Access = FileAccess.Write,
            UnixCreateMode = UnixFileMode.UserRead | UnixFileMode.UserWrite
        });
        try
        {
            using (file)
            {
                file.Write(System.Text.Encoding.ASCII.GetBytes(key));
            }
            File.Move(temp, KeyPath, overwrite: true);
        }
        finally
        {
            File.Delete(temp);
        }
    }

    private static string? FindSubtitleFFmpeg()
    {
        // Only the server operator can choose an executable. The dashboard can
        // opt into it, but cannot supply an arbitrary command or media path.
        var path = Environment.GetEnvironmentVariable("JRT_SUBTITLE_FFMPEG");
        if (!string.IsNullOrWhiteSpace(path))
        {
            return Path.IsPathFullyQualified(path) ? path : null;
        }

        // Jellyfin's Linux packages and official container install outside PATH.
        return OperatingSystem.IsLinux()
            ? Path.Combine(Path.GetPathRoot(AppContext.BaseDirectory)!, "usr", "lib", "jellyfin-ffmpeg", "ffmpeg")
            : null;
    }

    private static string FindBridge()
    {
        var directory = Path.GetDirectoryName(typeof(Plugin).Assembly.Location)!;
        // Manual packages contain a single native jrt. The catalog ZIP serves all hosts.
        var native = Path.Combine(directory, "jrt");
        if (File.Exists(native))
        {
            return native;
        }

        var os = OperatingSystem.IsLinux() ? "linux" : OperatingSystem.IsMacOS() ? "osx" : "unsupported";
        return Path.Combine(directory, $"jrt-{os}-{RuntimeInformation.ProcessArchitecture.ToString().ToLowerInvariant()}");
    }

    public override string Name => "Remote Transcode";
    public override Guid Id => new("ce6c4aeb-57d3-4b58-84c7-3bef893a96bd");
    public override string Description => "Send local-file HLS jobs to a remote FFmpeg worker.";

    public IEnumerable<PluginPageInfo> GetPages()
    {
        yield return new PluginPageInfo { Name = Name, EmbeddedResourcePath = GetType().Namespace + ".config.html" };
    }
}

public sealed class ServiceRegistrator : IPluginServiceRegistrator
{
    public void RegisterServices(IServiceCollection services, IServerApplicationHost applicationHost)
    {
        // Keep a single native manager. Its constructor clears the transcode
        // directory and subscribes to session events, so never construct a second one.
        var native = services.Last(d => !d.IsKeyedService && d.ServiceType == typeof(ITranscodeManager));
        var canRoute = native.ImplementationType?.FullName == "MediaBrowser.MediaEncoding.Transcoding.TranscodeManager";
        services.Remove(native);
        // Keep the global encoder (including Jellyfin's startup probes) unchanged.
        services.AddHttpContextAccessor();
        services.AddSingleton<RoutedEncoder>();
        RegisterExtractor<ISubtitleEncoder>(services, "MediaBrowser.MediaEncoding.Subtitles.SubtitleEncoder");
        RegisterExtractor<IAttachmentExtractor>(services, "MediaBrowser.MediaEncoding.Attachments.AttachmentExtractor");
        services.Replace(ServiceDescriptor.Singleton<EncodingHelper>(provider =>
            ActivatorUtilities.CreateInstance<EncodingHelper>(provider, provider.GetRequiredService<RoutedEncoder>())));
        services.AddSingleton<QueueCapture>();
        services.AddSingleton<VideoPlaylist>();
        services.AddSingleton<AssSubtitles>();
        services.Configure<MvcOptions>(options =>
        {
            options.Filters.AddService<QueueCapture>();
            options.Filters.AddService<VideoPlaylist>();
            options.Filters.AddService<AssSubtitles>();
        });
        services.AddSingleton<PredictionService>();
        // Preserve the original manager's lifetime and ownership. If another
        // plugin got here first, never hand it a job while remote mode is on.
        if (native.ImplementationInstance is ITranscodeManager existing)
        {
            services.AddKeyedSingleton(native, existing);
        }
        else
        {
            services.AddKeyedSingleton<ITranscodeManager>(native, (provider, _) =>
                (ITranscodeManager)(native.ImplementationFactory?.Invoke(provider)
                    ?? ActivatorUtilities.CreateInstance(provider, native.ImplementationType!,
                        canRoute ? [provider.GetRequiredService<RoutedEncoder>()] : [])));
        }

        services.AddSingleton<ITranscodeManager>(provider =>
            ActivatorUtilities.CreateInstance<RemoteManager>(provider,
                provider.GetRequiredKeyedService<ITranscodeManager>(native), canRoute));
    }

    private static void RegisterExtractor<T>(IServiceCollection services, string stockType) where T : class
    {
        var descriptor = services.LastOrDefault(d => !d.IsKeyedService && d.ServiceType == typeof(T));
        if (descriptor?.ImplementationType is not { } type || type.FullName != stockType
            || Plugin.SubtitleFFmpeg is not { } path || !File.Exists(path))
        {
            return;
        }

        // Only the stock extractors get this adapter. In particular they never
        // inherit the playback manager's async-local bridge selection.
        var index = services.IndexOf(descriptor);
        services[index] = ServiceDescriptor.Describe(typeof(T), provider =>
            ActivatorUtilities.CreateInstance(provider, type,
                RoutedEncoder.ForExtraction(provider.GetRequiredService<IMediaEncoder>(), path)), descriptor.Lifetime);
    }
}
