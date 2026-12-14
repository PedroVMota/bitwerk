#!/usr/bin/perl
# A small imitation of Claude Code: the same screens, keys and hooks, without
# any AI. The file `mode` next to it chooses how it starts; the text of a
# message chooses what it does. It writes what happened to the file `log`.
use strict;
use warnings;
use FindBin;
use JSON::PP;
use IPC::Open2;

$| = 1;
my $home = $FindBin::Bin;
my $json = JSON::PP->new->allow_nonref;
my $mode = slurp("$home/mode");
if (@ARGV && $ARGV[0] eq '--version') {
    print $mode eq 'old' ? "2.1.100 (Claude Code)\n" : "2.1.346 (Claude Code)\n";
    exit 0;
}
my %option;
for my $i (0 .. $#ARGV) { $option{ $ARGV[$i] } = $ARGV[ $i + 1 ] // '' if $ARGV[$i] =~ /^--/ }
my $id = $option{'--resume'} // $option{'--session-id'};
my $folder = $ENV{PWD} // '';
chomp($folder = `pwd`);
note("start " . ($option{'--resume'} ? 'resume' : 'new') . " $folder");
note("key present") if $ENV{ANTHROPIC_API_KEY};
if ($option{'--resume'} && $mode eq 'forgotten') {
    print "No conversation found with session ID: $id\r\n";
    exit 1;
}

system('stty', 'raw', '-echo');
my $rule = '─' x 120;
if ($mode eq 'trust' && !-e "$home/accepted") {
    print "\e[2J\e[H$rule\r\n Accessing workspace:\r\n\r\n ❯ No, exit\r\n   Yes, I trust this folder\r\n";
    print "\r\n enter to confirm · esc to cancel";
    if (key() ne 'y') {
        print "\e[2J\e[HClaude Code didn't start because this folder isn't trusted.\r\n";
        exit 1;
    }
    open my $file, '>', "$home/accepted";
    note("accepted $folder");
}
$SIG{TERM} = sub { hook('SessionEnd', reason => 'other'); note('end'); exit 143 };
if ($mode eq 'silent') { print "\e[2J\e[HSomething new\r\n"; sleep 60 }

my $text = '';
my $blind = 0;
draw();
hook('SessionStart', source => 'startup');
while (1) {
    my $key = key();
    if ($key eq "\x15") { $text =~ s/(?:\n|[^\n]+)$// }
    elsif ($key eq "\r") { my $message = $text; $text = ''; draw(); message($message) }
    elsif ($key ne "\e") { $text .= $key }
    draw();
}

sub message {
    my ($message) = @_;
    if ($message =~ /lost/) { note('lost a message'); return }
    my $answer = hook('UserPromptSubmit', prompt => $message);
    note("message " . $json->encode($message));
    note("context " . $answer->{hookSpecificOutput}{additionalContext}) if $answer;
    if ($message =~ /crash/) { print "\e[2J\e[Hfatal: something broke\r\n"; exit 3 }
    if ($message =~ /limit/) {
        return hook('StopFailure', error => 'rate_limit', last_assistant_message => 'Resets at 6pm');
    }
    if ($message =~ /back/) {
        # Stopped before it began: the message is put back.
        key();
        $text = $message;
        return hook('Interrupt', reason => 'stop');
    }
    if ($message =~ /long/) {
        1 while key() ne "\e";
        return hook('Interrupt', reason => 'stop');
    }
    if ($message =~ /approve (.*)/) {
        my %input = (command => $1, description => 'For the test');
        my $answer = hook('PermissionRequest', tool_name => 'Bash', tool_input => \%input);
        my $decision = $answer->{hookSpecificOutput}{decision};
        note("decision " . ($decision->{behavior} // 'none'));
        return hook('Interrupt', reason => 'stop') if $decision->{interrupt};
    }
    system('bwerk', 'say', 'working') if $message =~ /say/;
    hook('Stop', last_assistant_message => "done");
}

sub draw {
    (my $shown = $text) =~ s/\n/\r\n  /g;
    print "\e[2J\e[H$rule\r\n❯ $shown\e7\r\n$rule\r\n  manual mode on\e8";
}

sub key {
    my $key = '';
    sysread(STDIN, $key, 1) or exit 0;
    # The rest of a character of several bytes.
    my $more = ord($key) >= 0xf0 ? 3 : ord($key) >= 0xe0 ? 2 : ord($key) >= 0xc0 ? 1 : 0;
    sysread(STDIN, $key, 1, length $key) while $more-- > 0;
    return $key;
}

sub hook {
    my ($name, %fields) = @_;
    utf8::decode($_) for grep { !ref } values %fields;
    my $pid = open2(my $out, my $in, 'bwerk', 'hook');
    print $in JSON::PP->new->utf8->encode(
        { session_id => $id, hook_event_name => $name, %fields });
    close $in;
    local $/;
    my $answer = <$out>;
    waitpid $pid, 0;
    return $answer ? $json->decode($answer) : undef;
}

sub note {
    open my $file, '>>', "$home/log";
    print $file "$_[0]\n";
}

sub slurp {
    open my $file, '<', $_[0] or return '';
    local $/;
    my $text = <$file> // '';
    $text =~ s/\s+$//;
    return $text;
}
