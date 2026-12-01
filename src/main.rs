use std::io::{self, Write};

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut input = String::new();

    loop { // 智能体不是收到一次输入就结束，而是持续运行。
        print!("你> "); // print!() 不会自动换行，所以我们需要手动刷新输出缓冲区。
        io::stdout().flush()?; // 这里的 ? 会把 I/O 错误向上传递，由 main 返回错误，而不是直接 unwrap() 让程序崩溃。

        input.clear(); // 复用字符串缓冲区，但读取新输入前必须清空旧内容。

        let bytes_read = stdin.read_line(&mut input)?; // 表示输入流结束，否则失去标准输入后可能陷入异常循环。 这里的 ? 会把 I/O 错误向上传递，由 main 返回错误，而不是直接 unwrap() 让程序崩溃。
        if bytes_read == 0 {
            // 标准输入关闭，例如收到 EOF。
            break;
        }

        let text = input.trim();

        if text.is_empty() {
            continue;
        }

        if matches!(text, "/exit" | "/quit") {
            break;
        }

        println!("你输入了：{text}");
    }

    println!("再见！");
    Ok(())
}