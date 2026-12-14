#!/usr/bin/perl
# A small bwerk for tests: sends the command to the socket and prints the reply.
use strict;
use warnings;
use IO::Socket::UNIX;
use JSON::PP;

my $hook = @ARGV && $ARGV[0] eq 'hook';
local $/;
my $input = $hook ? <STDIN> : '';
my $json = JSON::PP->new->allow_nonref;
my %request = (v => 1, id => "$$-" . time . rand, session => $ENV{BITWERK_SESSION});
if ($hook) {
    @request{qw(cmd args)} = ('hook', { event => $json->decode($input) });
} else {
    my ($command, $text) = @ARGV;
    @request{qw(cmd args)} = ($command, { text => $text, ($command eq 'say' ? (show => []) : ()) });
}
my $socket = IO::Socket::UNIX->new(Peer => $ENV{BITWERK_SOCKET}) or exit($hook ? 0 : 3);
print $socket $json->encode(\%request), "\n";
$socket->flush;
my $reply = <$socket> or exit($hook ? 0 : 3);
my $answer = $json->decode($reply);
if ($hook) {
    print $json->encode($answer->{result}) if defined $answer->{result};
} else {
    print $answer->{text} // '', "\n";
    print STDERR $answer->{error}{message}, "\n" if $answer->{error};
}
exit($answer->{ok} ? 0 : 1);
