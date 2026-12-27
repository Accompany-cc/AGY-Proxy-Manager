using System;
using System.IO;
using AgyProxyManager;

internal static class IdentityTests
{
    public static void Run(Action<bool, string> check)
    {
        // Reference: ssh -G -F /dev/null <args>. Null leaves alias defaults to OpenSSH.
        var alias = new SshTarget("dev-alias", null, null);
        var explicitTarget = alias with { User = "Case", Port = 2222 };
        void Expect(SshTarget? expected, params string[] args) =>
            check(SshTarget.FromArguments(args) == expected, "SSH identity: " + string.Join(" ", args));
        void Reject(params string[] args)
        {
            bool rejected = false;
            try { SshTarget.FromArguments(args); }
            catch (InvalidDataException) { rejected = true; }
            check(rejected, "SSH reject: " + string.Join(" ", args));
        }

        Expect(alias, "Dev-Alias");
        Expect(alias, "-S", "none", "dev-alias", "-oControlPath=none");
        Expect(alias, "-F", Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".ssh", "config"), "dev-alias");
        Expect(explicitTarget, "Dev-Alias", "-p", "2222", "-lCase");
        Expect(explicitTarget, "-l", "Case", "dev-alias", "-Tp2222", "sh", "-p99");
        Expect(explicitTarget, "dev-alias", "-o", "User = Case", "-oPort=2222");
        Expect(explicitTarget, "-oUSER=Case", "dev-alias", "-o", "port 2222");
        Expect(explicitTarget, "ssh://Case@dev-alias:2222/", "-p2222", "-lCase");
        Expect(explicitTarget, "-p2222", "--", "Case@dev-alias", "-lother", "-p99");
        Expect(alias, "--", "dev-alias", "-p2222", "-G");
        Expect(alias, "dev-alias", "--", "-lCase", "-G");
        Expect(alias with { Port = 2222 }, "dev-alias", "-p2222", "--", "-lCase");
        Expect(alias, "dev-alias", "sh", "-s", "-p2222", "-lCase", "-G", "-oHostName=other");
        Expect(alias, "dev-alias", "-", "-p2222");
        Expect(null, "dev-alias", "-G");

        Reject("Case@dev-alias", "-lother");
        Reject("-lCase", "dev-alias", "-oUser=other");
        Reject("-p2222", "dev-alias", "-p3333");
        Reject("dev-alias", "-oPort=2222", "-p3333");
        Reject("ssh://dev-alias:2222", "-p3333");
        Reject("dev-alias:2222");
        Reject("dev-alias/");
        Reject("dev-alias", "-p");
        Reject("dev-alias", "-l", "");
        Reject("dev-alias", "-p0");
        Reject("dev-alias", "-oUser==Case");
        Reject("dev-alias", "-o", "User Case other");
        Reject("dev-alias", "-oHostName=other");
        Reject("dev-alias", "-Jjump");
        Reject("dev-alias", "-F", "other");
        Reject("dev-alias", "-S", "other");
        Reject("dev-alias", "-oControlPath=other");
    }
}
