# 非交互的 Bash（bash -c、脚本）启动时读这个文件。Git Bash 把自带的 ssh 排在 PATH 最前，这里换回来
__ioswitch_ssh=${BASH_SOURCE[0]%/*}
case $__ioswitch_ssh in
[A-Za-z]:/*)
    __ioswitch_drive=${__ioswitch_ssh%%:*}
    __ioswitch_ssh=/${__ioswitch_drive,,}${__ioswitch_ssh#*:}
    unset __ioswitch_drive
    ;;
esac
case $PATH in
"$__ioswitch_ssh":*) ;;
*) PATH=$__ioswitch_ssh:$PATH ;;
esac
unset __ioswitch_ssh
if [ -n "${IOSWITCH_BASH_ENV:-}" ]; then . "$IOSWITCH_BASH_ENV"; fi
