# Paddock Tinker runner for Perl. Piped on stdin; request in PADDOCK_TINKER_REQ.
package PaddockTinker;
use strict;
use warnings;
use JSON::PP ();
use MIME::Base64 ();
use Scalar::Util qw(blessed reftype refaddr);

my $json = JSON::PP->new->canonical->allow_nonref;
our $REQ = JSON::PP->new->utf8->decode(MIME::Base64::decode_base64(delete $ENV{PADDOCK_TINKER_REQ}));
open(my $OUT, '>&', \*STDOUT) or die;
binmode $OUT, ':utf8';
{ my $old = select $OUT; $| = 1; select $old; }

sub emit {
    my ($t, %f) = @_;
    $f{t} = $t;
    $f{n} = $REQ->{nonce} if $REQ->{nonce};
    print $OUT $json->encode(\%f), "\n";
}

sub flag { $_[0] ? JSON::PP::true() : JSON::PP::false() }

sub node {
    my ($v, $d, $seen) = @_;
    return { k => 'null' } unless defined $v;
    if (!ref $v) {
        return { k => 'int', v => 0 + $v } if $v =~ /^-?(?:0|[1-9]\d{0,14})$/;
        return { k => 'float', v => 0 + $v } if $v =~ /^-?\d+\.\d+$/;
        return { k => 'string', v => substr($v, 0, 20000), len => length $v, truncated => flag(length($v) > 20000) };
    }
    my $type = reftype $v;
    my $class = blessed $v;
    return { k => 'recursion', ref => '#' . refaddr $v } if $seen->{ refaddr $v };
    return { k => 'depth', class => $class || $type } if $d >= 6;
    local $seen->{ refaddr $v } = 1;
    if ($type eq 'HASH') {
        my @keys = sort keys %$v;
        my $n = @keys;
        splice @keys, 200 if @keys > 200;
        return { k => 'object', class => $class, id => '',
            props => [ map { { name => $_, vis => 'public', value => node($v->{$_}, $d + 1, $seen) } } @keys ] }
            if $class;
        return { k => 'array', len => $n, list => flag(0), truncated => flag($n > 200),
            items => [ map { { key => $_, value => node($v->{$_}, $d + 1, $seen) } } @keys ] };
    }
    if ($type eq 'ARRAY') {
        my $n = @$v;
        my $last = $n > 200 ? 199 : $n - 1;
        return { k => 'array', len => $n, list => flag(1), truncated => flag($n > 200),
            items => [ map { { key => $_, value => node($v->[$_], $d + 1, $seen) } } 0 .. $last ] };
    }
    return node($$v, $d + 1, $seen) if $type eq 'SCALAR' || $type eq 'REF';
    return { k => 'closure', file => '', line => 0 } if $type eq 'CODE';
    return { k => 'resource', type => $type };
}

sub user_line {
    for my $i (0 .. 20) {
        my @c = caller $i or last;
        return $c[2] if $c[1] eq 'tinker';
    }
    return undef;
}

package PaddockTinker::Out;
sub TIEHANDLE { return bless {}, shift }
sub PRINT {
    shift;
    PaddockTinker::emit('stdout', line => PaddockTinker::user_line(),
        text => join(defined $, ? $, : '', @_) . (defined $\ ? $\ : ''));
    return 1;
}
sub PRINTF { my $s = shift; my $f = shift; return $s->PRINT(sprintf $f, @_) }
sub BINMODE { return 1 }

package main;

sub dd {
    PaddockTinker::emit('dump', line => PaddockTinker::user_line(), value => PaddockTinker::node($_, 0, {})) for @_;
    return $_[0];
}

PaddockTinker::emit('start', driver => 'plain', language => 'perl', runtime => sprintf('Perl %vd', $^V));
tie *STDOUT, 'PaddockTinker::Out';
$SIG{__WARN__} = sub {
    my $m = shift;
    my ($line) = $m =~ /at tinker line (\d+)/;
    PaddockTinker::emit('warning', severity => 'warning', message => $m, file => 'tinker', line => 0 + ($line || 0));
};
chdir $PaddockTinker::REQ->{cwd};
unshift @INC, "$PaddockTinker::REQ->{cwd}/lib" if $PaddockTinker::REQ->{project};
my $ok = PaddockTinker::flag(1);
{
    my $code = $PaddockTinker::REQ->{code};
    my @value = eval "package main; no strict; use feature qw(say);\n#line 1 \"tinker\"\n$code\n";
    if (my $e = $@) {
        my ($line) = "$e" =~ /at tinker line (\d+)/;
        PaddockTinker::emit('error', class => ref($e) || 'PerlError', message => "$e", file => 'tinker', line => 0 + ($line || 0), trace => []);
        $ok = PaddockTinker::flag(0);
    }
    else {
        my @lines = grep { /\S/ && !/^\s*#/ } split /\n/, $code;
        if (@value && !(@lines && $lines[-1] =~ /^\s*(?:print|printf|say|dd)\b/)) {
            PaddockTinker::emit('result', line => undef,
                value => PaddockTinker::node(@value > 1 ? \@value : $value[0], 0, {}));
        }
    }
}
PaddockTinker::emit('end', ms => (times)[0] * 1000, memory_peak => 0, queries => 0, ok => $ok);
