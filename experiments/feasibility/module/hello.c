// Minimal loadable kernel module used to test whether GitHub-hosted runners
// allow building and loading out-of-tree modules.
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("ci-os feasibility probe module");
MODULE_AUTHOR("ci-os research");

static int __init hello_init(void)
{
	pr_info("ci-os probe: hello module loaded\n");
	return 0;
}

static void __exit hello_exit(void)
{
	pr_info("ci-os probe: hello module unloaded\n");
}

module_init(hello_init);
module_exit(hello_exit);
