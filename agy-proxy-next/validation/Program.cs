using System.Diagnostics;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;

// Only isolated, test-only builds route their child process to this binary.
if (args is ["-T", "--", "poc@127.0.0.1", "stream-check"]) {
    if (Environment.GetEnvironmentVariable("AGY_PROXY_SESSION_PIPE") != null ||
        Environment.GetEnvironmentVariable("ANTIGRAVITY_SSH_BIN") != null) return 42;
    Console.OpenStandardError().Write(new byte[] { 0, 255, 1, 128, 13, 10 });
    Console.OpenStandardInput().CopyTo(Console.OpenStandardOutput());
    return 17;
}
if (args.Length is not (2 or 4)) {
    Console.Error.WriteLine("Probe <Beta2> <PoC> [<Beta2-echo> <PoC-echo>]");
    return 1;
}
string system = Path.Combine(Environment.SystemDirectory, "OpenSSH", "ssh.exe");
var subjects = new[] { ("OpenSSH", system), ("Beta2", args[0]), ("Rust", args[1]) };
var samples = new List<object>();

async Task<(int Code, byte[] Out, byte[] Err, double Ms)> Run(string file, string[] argv, bool? permit = null, byte[]? input = null) {
    var pipeName = "agy-smart-" + Guid.NewGuid().ToString("N");
    using var pipe = permit == null ? null : new NamedPipeServerStream(pipeName, PipeDirection.InOut, 1,
        PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(20));
    var token = timeout.Token;
    var psi = new ProcessStartInfo(Path.GetFullPath(file)) {
        UseShellExecute=false, CreateNoWindow=true, RedirectStandardInput=true,
        RedirectStandardOutput=true, RedirectStandardError=true
    };
    foreach (string arg in argv) psi.ArgumentList.Add(arg);
    if(file != system) {
        psi.Environment["AGY_PROXY_SESSION_PIPE"]=pipeName;
        psi.Environment["ANTIGRAVITY_SSH_BIN"]=psi.FileName;
    }
    using var stdout = new MemoryStream(input?.Length ?? 8192);
    using var stderr = new MemoryStream();
    var watch = Stopwatch.StartNew();
    using var process = Process.Start(psi)!;
    try {
        var read = Task.WhenAll(process.StandardOutput.BaseStream.CopyToAsync(stdout,token),process.StandardError.BaseStream.CopyToAsync(stderr,token));
        if(pipe != null){
            await pipe.WaitForConnectionAsync(token);
            using var reader = new StreamReader(pipe, Encoding.UTF8, false, 1024, true);
            var line = await reader.ReadLineAsync(token) ?? throw new IOException("no authorization request");
            using var doc = JsonDocument.Parse(line);
            var target = doc.RootElement;
            if(target.EnumerateObject().Count()!=3 || target.GetProperty("Host").GetString()!="127.0.0.1" ||
               target.GetProperty("User").GetString()!="poc" || target.GetProperty("Port").ValueKind!=JsonValueKind.Null)
                throw new IOException("Invalid identity / unexpected fields");
            await pipe.WriteAsync(new byte[]{permit == true ? (byte)1 : (byte)0},token);
        }
        if(input!=null) await process.StandardInput.BaseStream.WriteAsync(input, token);
        process.StandardInput.Close();
        await Task.WhenAll(process.WaitForExitAsync(token),read);
        watch.Stop();
        return (process.ExitCode,stdout.ToArray(),stderr.ToArray(),watch.Elapsed.TotalMilliseconds);
    } finally { if(!process.HasExited) process.Kill(true); }
}

foreach (var (name,argv) in new (string,string[])[]{("version",["-V"]),("config",["-G","-T","-p","2202","--","localhost"]),("rejected-query",["-Q","not-a-query"])}) {
    var expected = await Run(system,argv);
    if ((name=="rejected-query") != (expected.Code!=0)) throw new Exception("Unexpected OpenSSH result");
    for(int i=-1;i<20;i++) {
        for(int j=0;j<3;j++) {
            var (label,exe)=subjects[(j+i+3)%3];
            var test=await Run(exe,argv);
            if(test.Code!=expected.Code || !test.Out.SequenceEqual(expected.Out) || !test.Err.SequenceEqual(expected.Err))
                throw new Exception($"{label} mismatch: {name} exit={test.Code} lengths={test.Out.Length}/{test.Err.Length}");
            if(i>=0) samples.Add(new { label, test=name, i, ms=test.Ms });
        }
    }
    Console.Error.WriteLine($"PASS {name}: identical raw stdout, stderr and exit code");
}
string[] request=["-T","--","poc@127.0.0.1","stream-check"];
for(int i=-1;i<10;i++) {
    foreach(var (label,exe) in subjects.Skip(1)) {
        var deny=await Run(exe,request,false);
        if(deny.Code!=255 || deny.Out.Length!=0 || Encoding.UTF8.GetString(deny.Err).Contains("stream-check")) throw new Exception("Deny failed");
        if(i>=0) samples.Add(new { label,test="deny",i,ms=deny.Ms });
    }
}
Console.Error.WriteLine("PASS denied by current-user named pipe, identity only");
if(args.Length==4){
    var bytes=new byte[16*1024*1024];
    new Random(17).NextBytes(bytes);
    for(int i=-1;i<7;i++) {
        for(int j=0;j<2;j++) {
            var k=(j+i+2)%2;
            var label=subjects[k+1].Item1;
            var r=await Run(args[2+k],request,true,bytes);
            if(r.Code!=17 || !bytes.SequenceEqual(r.Out) || !r.Err.SequenceEqual(new byte[]{0,255,1,128,13,10}))
                throw new Exception($"{label} binary roundtrip mismatch: {r.Code} {r.Out.Length} {r.Err.Length}");
            if(i>=0) samples.Add(new {label,test="16MiB-echo",i,ms=r.Ms});
        }
    }
    Console.Error.WriteLine("PASS 16 MiB binary fixture, separate stderr and exit 17");
}
Console.WriteLine(JsonSerializer.Serialize(samples));
return 0;
