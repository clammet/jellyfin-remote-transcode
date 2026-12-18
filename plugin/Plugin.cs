using System.Runtime.InteropServices;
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
    public bool PredictiveTranscode { get; set; }
    public string Worker { get; set; } = "127.0.0.1:9876";

    internal bool ValidEndpoint =>
        Uri.TryCreate("tcp://" + Worker, UriKind.Absolute, out var address)
        && address.Port > 0 && address.HostNameType is UriHostNameType.Dns or UriHostNameType.IPv4 or UriHostNameType.IPv6
        && string.Equals(Worker, address.Authority, StringComparison.OrdinalIgnoreCase);
}

public sealed class Plugin : BasePlugin<Configuration>, IHasWebPages
{
    public Plugin(IApplicationPaths paths, IXmlSerializer serializer) : base(paths, serializer)
    {
        Instance = this;
    }

    internal static Plugin? Instance { get; private set; }
    internal static string Bridge { get; } = FindBridge();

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
        // Only command generation and process launch need the adapter. All other
        // consumers (especially Jellyfin startup probes) keep the real encoder.
        services.AddHttpContextAccessor();
        services.AddSingleton<RoutedEncoder>();
        services.Replace(ServiceDescriptor.Singleton<EncodingHelper>(provider =>
            ActivatorUtilities.CreateInstance<EncodingHelper>(provider, provider.GetRequiredService<RoutedEncoder>())));
        services.AddSingleton<QueueCapture>();
        services.Configure<MvcOptions>(options => options.Filters.AddService<QueueCapture>());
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
}
